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

Environment: Wado 2026-12-07, wasmtime 51.0.0, clang 18.1.3, wasi-sdk 34
(clang 23.1.0), rustc 1.100.1, Ubuntu 24.04 x86_64 (Linux 6.18), a cloud VM.

## Method

Five rows per benchmark, and a sixth where the data fits a linear array:

| Row                      | Built with                                                                  | Runs on  |
| ------------------------ | --------------------------------------------------------------------------- | -------- |
| C (native)               | `clang -O3`                                                                 | the host |
| Rust (native)            | `rustc -C opt-level=3 -C codegen-units=1 -C panic=abort`                    | the host |
| C (Wasm)                 | wasi-sdk `clang --target=wasm32-wasip1 -O3 -msimd128`                       | wasmtime |
| Rust (Wasm)              | the same `rustc` flags, `--target wasm32-wasip1 -C target-feature=+simd128` | wasmtime |
| Wado (Wasm)              | `wado compile -O2`, no profile (no benchmark here records one)              | wasmtime |
| Wado (Wasm, LinearArray) | the same, over `<benchmark>_linear.wado`                                    | wasmtime |

Both C rows build with clang, so their gap is mostly Wasm rather than a change
of compiler, though the two clangs are versions 18 and 23. In an earlier run,
not repeated for these figures, gcc's native code ran fannkuch faster than
either.

The LinearArray row is the Wado program with each `List` of numbers made a
`LinearArray`, which lives in linear memory, and is otherwise unchanged, index
checks included. A linear array holds numbers only, so data that is not
numbers becomes numbers: the interpreter's program of `variant`s becomes an
opcode and an argument per instruction, C's layout. For fannkuch, the gap
between the two Wado rows is what the WasmGC heap costs; for the interpreter
it also holds that change of dispatch, which its section separates. N-body and
binary-trees have no such row: N-body's bodies are structs, and binary-trees
measures the allocator itself.

Every Wasm row runs on the `wasmtime` CLI, the version Wado embeds, under one
set of flags (`WASMTIME_FLAGS` in [`run.sh`](./run.sh)). Spectre mitigation is
off, as in `benchmark/`, since the native rows run unguarded. The GC settings
are those `wado run` uses and reach only Wado, the one row that allocates on the
GC heap. No row runs `wasm-opt`.

Each program times itself with one harness ([`common/`](./common/), and
`core:benchmark` for Wado): one warmup, then batches calibrated to about one
second. Each figure in a results table is the best of three runs. `vs best` is
the fastest row's throughput over this row's (1.00x = fastest).

The prose under a table separates what was measured from what was not. An
experiment a section reports, such as a changed copy of a program, is one run,
compared with a row run in the same session; those copies are not in this
directory. A reason not measured is marked as such. The VM's speed differs
between days by as much as a quarter, so only figures from one run compare.

## Results

### N-body

Five planets under gravity, 100,000 steps per iteration: scalar `f64`
arithmetic over a small array of structs. Result: `-0.169079859`.

| Implementation |      Throughput | ms/iter | vs best |
| -------------- | --------------: | ------: | ------- |
| C (native)     | 21.14 M steps/s |   4.731 | 1.41x   |
| Rust (native)  | 29.75 M steps/s |   3.361 | 1.00x   |
| C (Wasm)       | 21.02 M steps/s |   4.757 | 1.42x   |
| Rust (Wasm)    | 29.32 M steps/s |   3.411 | 1.01x   |
| Wado (Wasm)    | 15.95 M steps/s |   6.268 | 1.86x   |

C and Rust both size the array at five bodies, a constant, yet compile it
differently. In Rust's Wasm code the loop over steps holds all ten pairs,
unrolled, two at a time in SIMD (`f64x2`), and reads and writes no linear
memory: the 35 numbers of the five bodies live in registers and the native
stack. In C's, `advance` stays a loop over pairs, one at a time, over the
bodies in linear memory, with 38 memory accesses in its loops. Why LLVM
promotes Rust's array and not C's was not examined.

Natively, Rust with vectorization off (`-C no-vectorize-loops -C no-vectorize-slp`) ran 1.29x the time of Rust beside it, still ahead of C.
Rust written with `bodies[i]` and `bodies[j]` instead of `split_at_mut` ran as
fast as the original, so the borrow it proves is not what makes the
difference. C with vectorization off ran 0.94x the time of C, and C (Wasm)
with the count read at run time and vectorization off 0.99x the time of
C (Wasm).

Wado's bodies are a `List` of GC structs. Wado's own index checks are gone: the
optimizer proves each index in range, and moves the read of `bodies[i]` out of
the loop over `j`, behind that loop's entry test, since the loop may run zero
times and `array.get` traps. What remains is the `array.get` of `bodies[j]` in
each pair. In wasmtime's disassembly of the loop, that is about fifteen
instructions: an index check, an address computation, and two null checks of
the same register. Each field read or write of a GC struct there is a single
load or store with no check, as in linear memory. These are read from the
code, not timed.

Taking the five bodies out of the `List` once per step and passing them to an
inlined pair function, which leaves no `array.get` among the pairs, ran 1.02x
the time of C (Wasm) beside it. That copy also unrolls the pairs, which C's
code does not, and the two changes were not timed apart.

### Fannkuch-redux

Every permutation of 1..9, each flipped until 1 is first: small integer arrays
and short, data-dependent loops. Result: `8629 30`.

| Implementation           |      Throughput | ms/iter | vs best |
| ------------------------ | --------------: | ------: | ------- |
| C (native)               | 23.14 M perms/s |  15.685 | 1.00x   |
| Rust (native)            | 19.55 M perms/s |  18.562 | 1.18x   |
| C (Wasm)                 | 18.01 M perms/s |  20.145 | 1.28x   |
| Rust (Wasm)              | 18.45 M perms/s |  19.671 | 1.25x   |
| Wado (Wasm)              | 11.39 M perms/s |  31.847 | 2.03x   |
| Wado (Wasm, LinearArray) | 19.14 M perms/s |  18.955 | 1.21x   |

C and Rust index linear memory, where wasmtime adds no check of its own: a
guard region of virtual memory catches an access out of range. C's Wasm row
pays in two other places, counted with callgrind in an earlier run, not
repeated for these figures:

| Where C (Wasm) spends more         | C (native) |  C (Wasm) |
| ---------------------------------- | ---------: | --------: |
| Instructions in the benchmark body |      88.7M |      130M |
| Instructions in `memory.copy`      |          — | about 22M |

Read from the disassembly, Cranelift emits more instructions than LLVM for the
same loop: it extends each 32-bit address to 64 bits, does not rotate loops,
and spills more. Each `memory.copy` of a few bytes is a call out of the
compiled code into wasmtime.

A Wado `List` is a GC array, and wasmtime checks the null, the index and the
address of each `array.get` and `array.set`. That is the whole of Wado's gap:
the LinearArray row runs ahead of both other Wasm rows, its index checks still
in place.

### Binary-trees

Builds and walks one tree of depth 15, then many of depth 4 to 14 beside one
long-lived tree of depth 14: one allocation per node, most dying young.
Result: `3222190` nodes.

| Implementation |       Throughput | ms/iter | vs best |
| -------------- | ---------------: | ------: | ------- |
| C (native)     |  79.23 M nodes/s |  40.670 | 1.43x   |
| Rust (native)  |  73.92 M nodes/s |  43.591 | 1.53x   |
| C (Wasm)       |  74.71 M nodes/s |  43.129 | 1.52x   |
| Rust (Wasm)    |  55.78 M nodes/s |  57.764 | 2.03x   |
| Wado (Wasm)    | 113.32 M nodes/s |  28.435 | 1.00x   |

C calls `malloc` and `free` per node, Rust allocates a `Box` and drops it: glibc
natively, wasi-libc's dlmalloc and Rust's dlmalloc in Wasm. Wado allocates on
the WasmGC heap, and frees nothing itself.

The collector does run. wasmtime's trace log (`WASMTIME_LOG=wasmtime::runtime::vm::gc=trace`)
counts 40 collections in one run of the benchmark, each leaving 1 to 1.7 MiB
live of a heap that starts at 256 MiB, the size `wado run` sets. The run's
resident memory peaks at 275 MiB. A copying collector allocates by bumping a
pointer and copies only what is live, so each collection touches about a
megabyte while the nodes that died before it cost nothing to free.

How much of the time the collections take was not measured. A smaller heap
changes it: in single runs, a 16 MiB initial heap ran 0.88x the time of
256 MiB, collecting more often over a heap that fits in cache, and a 1 MiB one
ran 1.49x.

### Bytecode interpreter

A stack machine running a counted loop of 1,000,000 iterations, 17 instructions
each: one dispatch per instruction. Result: `2028822816`.

| Implementation           |        Throughput | ms/iter | vs best |
| ------------------------ | ----------------: | ------: | ------- |
| C (native)               | 948.56 M instrs/s |  17.922 | 1.00x   |
| Rust (native)            | 865.64 M instrs/s |  19.639 | 1.10x   |
| C (Wasm)                 | 914.90 M instrs/s |  18.581 | 1.04x   |
| Rust (Wasm)              | 415.10 M instrs/s |  40.954 | 2.29x   |
| Wado (Wasm)              | 190.78 M instrs/s |  89.108 | 4.97x   |
| Wado (Wasm, LinearArray) | 532.93 M instrs/s |  31.898 | 1.78x   |

C dispatches with a `switch` on an `enum` field, Rust and Wado with a `match` on
an enum with payloads. Each instruction reads and writes a 256-slot stack.

Rust checks every index; in Wasm each check is a `br_if` out of the nested
blocks of its `br_table`. The other half of its gap is inlining: the
interpreter's loop, inlined into the harness, keeps less in registers and
spills the stack's base. With `get_unchecked` and `#[inline(never)]` on the
loop, Rust (Wasm) ran level with C (Wasm), in an earlier run not repeated for
these figures.

Wado's program and stack are GC arrays, and its `variant` is a GC struct per
case, told apart by one `ref.test` after another. Changing one thing at a time,
in this order, shows where the time goes, each row's time over that of C
(Wasm) beside it:

| Wado interpreter, cumulative                      | vs C (Wasm) |
| ------------------------------------------------- | ----------: |
| The Wado row: `List` and `variant`                |       4.40x |
| Stack and registers in `LinearArray`, `unchecked` |       2.85x |
| Program a `List` of `enum` opcode and argument    |       1.92x |
| Program in `LinearArray` too, `unchecked`         |       0.97x |

In that order, of the gap to C, the stack's GC array accounts for 46%,
telling the variant's cases apart for 27%, and fetching each instruction from
a GC array of structs for 28%. Another order would split it differently. The
first and the last are array access. The middle one is dispatch, and it follows
from how Wado represents a `variant`: a GC struct type per case. A tag field
read by a `br_table` would be another representation; it was not measured.

The LinearArray row keeps its index checks: in its compiled code, each read of
the program and each access to the stack and registers tests its index. The
indices are `pc`, `sp` and a register number, which the program sets, so no
loop bound holds them in range. Marking those accesses `unchecked` brings it to
the last row of the table.

Wado compiles each of these `match`es, on a `variant`, an `enum` or an
integer, to a chain of tests, one case after another; C's `switch` becomes a
jump table. The last row reaches C with the chain in place, so on this program
of 17 instructions in a fixed order the chain costs little. A program whose
dispatch the branch predictor cannot learn was not measured.

## Summary

The cost of Wasm for one language is its Wasm row over its native row. The
cost of Wado within Wasm is each Wado row over the faster of C (Wasm) and Rust
(Wasm), the "other Wasm" below.

| Benchmark      | C: Wasm / native | Rust: Wasm / native | Wado / other Wasm | Wado LinearArray / other Wasm |
| -------------- | ---------------: | ------------------: | ----------------: | ----------------------------: |
| N-body         |            1.01x |               1.01x |             1.84x |                             — |
| Fannkuch-redux |            1.28x |               1.06x |             1.62x |                         0.96x |
| Binary-trees   |            1.06x |               1.33x |             0.66x |                             — |
| Interpreter    |            1.04x |               2.09x |             4.80x |                         1.72x |

## Running

```sh
mise run benchmark-wasm-all             # every benchmark, from the repository root
mise run -C benchmark-wasm nbody        # one: nbody, fannkuch, binary-trees, interp
mise exec -- node benchmark/pick.ts run1.log run2.log run3.log   # best of three
```

`benchmark-wasm-all` first builds the wasmtime CLI from `vendor/wasmtime`.
Running one benchmark alone needs that build (`mise run build-wasmtime`).
Prerequisites: the system's `clang` (`/usr/bin/clang`, or `NATIVE_CC`), `rustc` with the `wasm32-wasip1` target, and wasi-sdk,
which `mise install` in this directory provides. `WASMTIME_EXTRA_FLAGS` appends
flags to every Wasm row.
