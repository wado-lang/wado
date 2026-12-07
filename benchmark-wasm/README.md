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
of compiler, though the two clangs are versions 18 and 23.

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

Each benchmark's prose is in two parts. Observed holds what was seen, each
sentence naming how: timed, read from the disassembly wasmtime emits
(`wasmtime objdump`), read from the WIR Wado emits (`wado dump`), or read from a
log. Not verified holds the explanations no observation checked, and the
questions left open.

A timed experiment in the prose, such as a changed copy of a program, is one
run, compared with a row run in the same session; those copies are not in this
directory. The VM's speed differs between days by as much as a quarter, so
only figures from one session compare.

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

#### Observed

C and Rust both size the array at five bodies, a constant. In the disassembly
of Rust (Wasm), the loop over steps holds all ten pairs, unrolled and computed
two at a time in SIMD (`f64x2`), and reads and writes no linear memory: the 35
numbers of the five bodies stay in registers and the native stack. In that of
C (Wasm), `advance` is a loop over pairs, one at a time, over the bodies in
linear memory, with 38 memory accesses in its loops.

Timed, natively: Rust with vectorization off (`-C no-vectorize-loops -C no-vectorize-slp`) ran 1.29x the time of Rust, still ahead of C. Rust
written with `bodies[i]` and `bodies[j]` in place of `split_at_mut` ran as
fast as the original, so the borrow `split_at_mut` proves does not make the
difference. C with vectorization off ran 0.94x the time of C. Timed in Wasm:
C with the count read at run time and vectorization off ran 0.99x the time of
C (Wasm).

Wado's bodies are a `List` of GC structs. In the WIR, Wado's own index checks
are gone: the optimizer proves each index in range, and moves the read of
`bodies[i]` out of the loop over `j`, behind that loop's entry test, since the
loop may run zero times and `array.get` traps. What remains is the `array.get`
of `bodies[j]` in each pair. In the disassembly, that `array.get` is about
fifteen instructions: an index check, an address computation, and two null
checks of the same register. Each field read or write of a GC struct is a
single load or store with no check, as in linear memory.

Timed: a copy of the Wado program that takes the five bodies out of the `List`
once per step and passes them to an inlined pair function, leaving no
`array.get` among the pairs, ran 1.02x the time of C (Wasm).

#### Not verified

- That the `array.get` is the whole of Wado's gap. The copy above also unrolls
  the pairs, which C's code does not, and the two changes were not timed apart.
- Why LLVM keeps Rust's array out of memory and not C's.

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

#### Observed

Timed: the LinearArray row, its index checks still in place, runs ahead of
both other Wasm rows, so the GC arrays are the whole of the Wado row's gap. In
the disassembly of the Wado row, wasmtime tests the null and the index of the
GC arrays' accesses. In that of C (Wasm), an access of linear memory is a
plain load or store, with no test: a guard region of virtual memory catches
one out of range.

Counted with callgrind in an earlier session, not repeated for these figures,
C (Wasm) spends more than C (native) in two places:

| Where C (Wasm) spends more         | C (native) |  C (Wasm) |
| ---------------------------------- | ---------: | --------: |
| Instructions in the benchmark body |      88.7M |      130M |
| Instructions in `memory.copy`      |          — | about 22M |

In the disassembly of that session, Cranelift emits more instructions than
LLVM for the same loop: it extends each 32-bit address to 64 bits, does not
rotate loops, and spills more. Each `memory.copy` of a few bytes is a call out
of the compiled code into wasmtime.

#### Not verified

- In that earlier session, gcc's native code ran fannkuch faster than either
  clang row. It was not timed again.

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

#### Observed

wasmtime's trace log (`WASMTIME_LOG=wasmtime::runtime::vm::gc=trace`) counts
40 collections in one run of the benchmark, each leaving 1 to 1.7 MiB live of
a heap that starts at 256 MiB, the size `wado run` sets. The run's resident
memory peaks at 275 MiB, read from `/proc`. Timed: a 16 MiB initial heap ran
0.88x the time of 256 MiB, and a 1 MiB one 1.49x.

#### Not verified

- Why Wado is fastest. The expected reason: wasmtime's copying collector
  allocates by bumping a pointer and copies only what is live, so each
  collection touches about a megabyte and a node that died before it costs
  nothing to free.
- How much of the time the collections take.
- Why a 16 MiB heap runs faster. A heap that fits in cache is the expected
  reason.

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

#### Observed

Wado's program and stack are GC arrays, and its `variant` is a GC struct type
per case. In the WIR, the `match` tells the cases apart by one `ref.test` after
another. Timed, changing one thing at a time in this order, each row's time
over that of C (Wasm) beside it:

| Wado interpreter, cumulative                      | vs C (Wasm) |
| ------------------------------------------------- | ----------: |
| The Wado row: `List` and `variant`                |       4.40x |
| Stack and registers in `LinearArray`, `unchecked` |       2.85x |
| Program a `List` of `enum` opcode and argument    |       1.92x |
| Program in `LinearArray` too, `unchecked`         |       0.97x |

In that order, of the gap to C, the stack's GC array accounts for 46%,
telling the variant's cases apart for 27%, and fetching each instruction from
a GC array of structs for 28%. The first and the last are array access; the
middle one is dispatch.

In the WIR of the LinearArray row, each read of the program and each access to
the stack and registers tests its index. The indices are `pc`, `sp` and a
register number, which the program's data sets. Marking those accesses
`unchecked` brings it to the last row of the table.

Most of what those checks cost is not the tests. Timed, each over the
LinearArray row with its accesses marked `unchecked`:

| LinearArray row                                                   |  Time |
| ----------------------------------------------------------------- | ----: |
| Checked, as in the table above                                    | 1.61x |
| Checked, a failure trapping without a message (`-f bare-asserts`) | 1.20x |
| `unchecked`                                                       | 1.00x |

In the disassembly, a failing check's path builds its message, a `String` on
the GC heap, and calls the function that reports it, all inside the
interpreter's loop. With that path present, linear memory's base address is
spilled to the stack and loaded again for each access: the `ADD` instruction's
arm is about 19 machine instructions. Without the message it is 13, the base
held in a register, and `unchecked` 9.

In the WIR, Wado compiles each of these `match`es, on a `variant`, an `enum`
or an integer, to a chain of tests, one case after another; `match_to_switch`
makes a `br_table` only of a match covering 12 values or more, and this one
covers 10. In the disassembly, C's `switch` becomes a jump table. The last row
reaches C with the chain in place.

Timed, a compiler with that minimum lowered to 4, so these matches become
`br_table`s, against the chain, each arm's time over the chain's:

| Ten-way `match`                                        | `br_table` |
| ------------------------------------------------------ | ---------: |
| The interpreter, all `LinearArray`, `unchecked`        |      1.07x |
| The interpreter, a `List` of `enum` opcodes            |      0.93x |
| Over a million random opcodes, an arithmetic step each |      1.13x |
| Over opcodes in a cycle of ten                         |      0.93x |
| Over 4,096 random opcodes, repeated                    |       4.7x |

The branch predictor learns the chain over 4,096 opcodes repeated, and not the
`br_table`'s one indirect jump: the chain ran 1.12x its time over the cycle,
the `br_table` 5.6x. The figures are the mean of three runs of each arm,
alternated.

#### Not verified

- How another order of the changes would split the gap.
- Whether a `variant` represented by a tag field, read by a `br_table`, would
  dispatch faster than the chain of `ref.test`s.
- Why the optimizer leaves the LinearArray row's checks. The expected reason:
  no loop bound holds `pc` or `sp` in range.
- Whether a failing check's path kept out of the loop, its message intact,
  would cost what `-f bare-asserts` does.
- Rust (Wasm)'s gap, measured in an earlier session and not timed again.
  There, Rust checked every index, each check a `br_if` out of the nested
  blocks of its `br_table`, and its loop, inlined into the harness, kept less
  in registers and spilled the stack's base. With `get_unchecked` and
  `#[inline(never)]` on the loop, Rust (Wasm) ran level with C (Wasm).

### Wado with a profile

The Wado rows above compile without a profile. C and Rust compile without one
too, so the rows compare as they are.

#### Observed

Timed: each Wado program given a `#[workload]` test, profiled with
`wado test --pgo`, and compiled with that profile and without it, the two
alternated, three runs each. Each figure is the mean time with the profile over
the mean without:

| Program                     | With a profile |
| --------------------------- | -------------: |
| N-body                      |          0.98x |
| Fannkuch-redux              |          0.98x |
| Fannkuch-redux, LinearArray |          0.95x |
| Binary-trees                |          0.90x |
| Interpreter                 |          0.99x |
| Interpreter, LinearArray    |          1.28x |

The runs of one arm differed by as much as 20%, so only the last row stands
clear of the noise. In its WIR, the profile leaves `LinearArray::filled`, which
runs once, out of line: the stack's length reaches the loop as a value rather
than the constant 256, and each stack check compares against it.

Timed, on the interpreter's LinearArray row, three runs of each beside the
others, each mean over that of `-f bare-asserts`, whose failure traps without a
call: the row's own checks ran 1.41x. Checks written in the program instead,
whose failure calls a function taking the index and the length, ran 1.30x, and
with a `String` too, 1.26x: what the call takes does not decide its cost. In a trace of
`cold_outline` (`WADO_TRACE=cold_outline`), none of the interpreter's failure
paths is moved out of its function.

#### Not verified

- Why a call on a failing check's path, whatever it takes, costs what it does.
  Its arguments do not decide it.
- Whether the slower interpreter row is the length alone: the profile also
  marks other branches likely and unlikely.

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
