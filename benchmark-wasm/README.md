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
language's Wasm row and its native row is Wasm. Each Wasm row runs on two
engines, wasmtime and Node's V8, so a gap between the two is the engine, along
with the differences of host that [Method](#method) lists.

Environment: Wado 2026-12-07, wasmtime 51.0.0, Node 26.13.0 (V8 14.6), jco
1.43.0, clang 18.1.3, wasi-sdk 34 (clang 23.1.0), rustc 1.100.1, Ubuntu 24.04
x86_64 (Linux 6.18), a cloud VM.

## Method

Eight rows per benchmark, and two more where the data fits a linear array:

| Row                          | Built with                                                                  | Runs on  |
| ---------------------------- | --------------------------------------------------------------------------- | -------- |
| C (native)                   | `clang -O3`                                                                 | the host |
| Rust (native)                | `rustc -C opt-level=3 -C codegen-units=1 -C panic=abort`                    | the host |
| C (wasmtime)                 | wasi-sdk `clang --target=wasm32-wasip1 -O3 -msimd128`                       | wasmtime |
| Rust (wasmtime)              | the same `rustc` flags, `--target wasm32-wasip1 -C target-feature=+simd128` | wasmtime |
| Wado (wasmtime)              | `wado compile -O2 -f bare-asserts -f no-pgo`                                | wasmtime |
| Wado (wasmtime, LinearArray) | the same, over `<benchmark>_linear.wado`                                    | wasmtime |
| C (Node)                     | the module of C (wasmtime)                                                  | Node     |
| Rust (Node)                  | the module of Rust (wasmtime)                                               | Node     |
| Wado (Node)                  | Wado (wasmtime)'s flags and `-f no-wide-arithmetic`, transpiled by jco      | Node     |
| Wado (Node, LinearArray)     | the same, over `<benchmark>_linear.wado`                                    | Node     |

On Node, C and Rust run under Node's own WASI (`node:wasi`,
[`common/wasi.mjs`](./common/wasi.mjs)). Node does not run a component, so
jco transpiles Wado's into core modules and the JS that links them, with its
WASI shim ([`common/jco.mjs`](./common/jco.mjs)). V8 has no wide-arithmetic,
which `-f no-wide-arithmetic` keeps Wado from emitting.

Every C row builds with clang, but not one version: 18 natively and 23 for
Wasm. How much of the gap between native and Wasm the version makes was not
measured. Each Wasm row's two engines run one module, except Wado's, whose Node
build leaves wide-arithmetic out.

Wado keeps every check it cannot prove away; `-f bare-asserts` makes a failed
one trap without a message, as C's code gives none. A failed check's message is
built and reported by a call, and that call alone slows the loop around it,
which would measure the message rather than the check: the interpreter's
section shows by how much. No row uses a profile: `-f no-pgo` for Wado, whose
effect the section [Wado with a profile](#wado-with-a-profile) shows.

The LinearArray row is the Wado program with each `List` of numbers made a
`LinearArray`, which lives in linear memory, its index checks included. It
changes what `LinearArray` lacks besides: with no `push`, fannkuch fills its
first array by index, and with no swap by tuple assignment, it swaps through a
temporary, two changes its section times on a `List`. A linear array holds
numbers only, so data that is not numbers becomes numbers: the interpreter's
program of `variant`s becomes two arrays, one of opcodes and one of arguments,
the fields of C's `Instr`. For the interpreter, the gap between the two Wado
rows on one engine holds that change of dispatch, which its section separates. N-body and
binary-trees have no such row: N-body's bodies are structs, and binary-trees
measures the allocator itself.

Every wasmtime row runs on the `wasmtime` CLI, the version Wado embeds, under one
set of flags (`WASMTIME_FLAGS` in [`run.sh`](./run.sh)). Spectre mitigation is
off, as in `benchmark/`, since the native rows run unguarded. The GC settings
are those `wado run` uses and reach only Wado, the one row that allocates on the
GC heap. No row runs `wasm-opt`.

Each program times itself with one harness ([`common/`](./common/), and
`core:benchmark` for Wado): one warmup, then batches calibrated to about one
second. Each figure in a results table is the best of three runs. `vs C (native)` is this row's time over C (native)'s (below 1.00x = faster).

Each benchmark's prose is in two parts. Observed holds what was seen, each
sentence naming how: timed, read from the disassembly wasmtime emits
(`wasmtime objdump`), read from the WIR Wado emits (`wado dump`), or read from a
log. Not verified holds the explanations no observation checked, and the
questions left open.

A timed experiment in the prose, such as a changed copy of a program, is the
mean of three rounds, each running every experiment's arms once beside C
(native), and its figure is its time over C (native)'s in those rounds. The
copies are not in this directory. The VM's speed differs between days by as
much as a quarter, so only figures from one session compare.

## Results

### N-body

Five planets under gravity, 100,000 steps per iteration: scalar `f64`
arithmetic over a small array of structs. Result: `-0.169079859`.

| Implementation  |      Throughput | ms/iter | vs C (native) |
| --------------- | --------------: | ------: | ------------: |
| C (native)      | 19.74 M steps/s |   5.065 |         1.00x |
| Rust (native)   | 30.19 M steps/s |   3.312 |         0.65x |
| C (wasmtime)    | 20.61 M steps/s |   4.853 |         0.96x |
| Rust (wasmtime) | 28.20 M steps/s |   3.546 |         0.70x |
| Wado (wasmtime) | 15.97 M steps/s |   6.262 |         1.24x |
| C (Node)        | 19.58 M steps/s |   5.106 |         1.01x |
| Rust (Node)     | 28.34 M steps/s |   3.529 |         0.70x |
| Wado (Node)     | 19.22 M steps/s |   5.204 |         1.03x |

#### Observed

C and Rust both size the array at five bodies, a constant. In the disassembly
of Rust (wasmtime), the loop over steps holds all ten pairs, unrolled and computed
two at a time in SIMD (`f64x2`), and reads and writes no linear memory: the 35
numbers of the five bodies stay in registers and the native stack. In that of
C (wasmtime), `advance` is a loop over pairs, one at a time, over the bodies in
linear memory, with 38 memory accesses in its loops.

Timed, each copy's time over C (native)'s:

| Copy                                                                           |  Time |
| ------------------------------------------------------------------------------ | ----: |
| Rust (native), vectorization off (`-C no-vectorize-loops -C no-vectorize-slp`) | 0.87x |
| Rust (native), `bodies[i]` and `bodies[j]` in place of `split_at_mut`          | 0.68x |
| C (native), vectorization off                                                  | 0.91x |
| C (wasmtime), the count read at run time and vectorization off                 | 1.02x |

Rust without vectorization still runs ahead of C, and Rust indexing the array
runs as fast as the Rust row, so the borrow `split_at_mut` proves does not make
the difference.

Wado's bodies are a `List` of GC structs. In the WIR, Wado's own index checks
are gone: the optimizer proves each index in range, and moves the read of
`bodies[i]` out of the loop over `j`, behind that loop's entry test, since the
loop may run zero times and `array.get` traps. What remains is the `array.get`
of `bodies[j]` in each pair. In the disassembly, that `array.get` is about
fifteen instructions: an index check, an address computation, and two null
checks of the same register. Each field read or write of a GC struct is a
single load or store with no check, as in linear memory.

Timed, each Wado copy on wasmtime, its time over C (native)'s:

| Copy                                                                                                 |  Time |
| ---------------------------------------------------------------------------------------------------- | ----: |
| The five bodies taken out of the `List` once per step, the pairs unrolled, no `array.get` among them | 1.01x |
| The pairs unrolled, each still indexing the `List`, `bodies[0]` to `bodies[4]`                       | 1.06x |

In the WIR of the second, the optimizer reads each of the five bodies from the
`List` once per step, whatever the pairs index.

#### Not verified

- Whether the `array.get` of `bodies[j]` in each pair, rather than the loop
  around it, is what Wado pays. Both copies above remove the two together. The
  expected reason is the `array.get`, as C's code keeps its loop and runs as
  fast.
- Why LLVM keeps Rust's array out of memory and not C's.

### Fannkuch-redux

Every permutation of 1..9, each flipped until 1 is first: small integer arrays
and short, data-dependent loops. Result: `8629 30`.

| Implementation               |      Throughput | ms/iter | vs C (native) |
| ---------------------------- | --------------: | ------: | ------------: |
| C (native)                   | 22.67 M perms/s |  16.006 |         1.00x |
| Rust (native)                | 18.93 M perms/s |  19.170 |         1.20x |
| C (wasmtime)                 | 17.46 M perms/s |  20.785 |         1.30x |
| Rust (wasmtime)              | 18.38 M perms/s |  19.744 |         1.23x |
| Wado (wasmtime)              | 11.39 M perms/s |  31.865 |         1.99x |
| Wado (wasmtime, LinearArray) | 19.68 M perms/s |  18.435 |         1.15x |
| C (Node)                     | 12.53 M perms/s |  28.959 |         1.81x |
| Rust (Node)                  | 17.93 M perms/s |  20.239 |         1.26x |
| Wado (Node)                  | 19.96 M perms/s |  18.184 |         1.14x |
| Wado (Node, LinearArray)     | 20.97 M perms/s |  17.304 |         1.08x |

#### Observed

Timed on wasmtime, each time over C (native)'s:

| Wado fannkuch                                                                       |  Time |
| ----------------------------------------------------------------------------------- | ----: |
| The Wado row                                                                        | 1.97x |
| `List`, filled by index and swapping through a temporary, as the LinearArray row is | 1.96x |
| The LinearArray row                                                                 | 1.19x |

The LinearArray row's two changes besides the arrays make no difference, so on
wasmtime the GC arrays are the Wado row's gap. On Node, the two Wado rows run
nearly level. In
the disassembly of the Wado row, wasmtime tests the null and the index of the
GC arrays' accesses. In that of C (wasmtime), an access of linear memory is a
plain load or store, with no test: a guard region of virtual memory catches
one out of range.

Counted with callgrind in an earlier session, not repeated for these figures,
C (wasmtime) spends more than C (native) in two places:

| Where C (wasmtime) spends more     | C (native) | C (wasmtime) |
| ---------------------------------- | ---------: | -----------: |
| Instructions in the benchmark body |      88.7M |         130M |
| Instructions in `memory.copy`      |          — |    about 22M |

In the disassembly of that session, Cranelift emits more instructions than
LLVM for the same loop: it extends each 32-bit address to 64 bits, does not
rotate loops, and spills more. Each `memory.copy` of a few bytes is a call out
of the compiled code into wasmtime.

Timed: built with `gcc -O3` (gcc 13), the C program ran natively 0.92x the
time of C (native), the clang build.

#### Not verified

- Why the Wado row's GC arrays cost little on Node and much on wasmtime: how V8
  compiles `array.get` was not read.
- Why C runs slower on Node than on wasmtime, Rust not.

### Binary-trees

Builds and walks one tree of depth 15, then many of depth 4 to 14 beside one
long-lived tree of depth 14: one allocation per node, most dying young.
Result: `3222190` nodes.

| Implementation  |       Throughput | ms/iter | vs C (native) |
| --------------- | ---------------: | ------: | ------------: |
| C (native)      |  68.55 M nodes/s |  47.003 |         1.00x |
| Rust (native)   |  71.06 M nodes/s |  45.343 |         0.96x |
| C (wasmtime)    |  71.91 M nodes/s |  44.809 |         0.95x |
| Rust (wasmtime) |  53.74 M nodes/s |  59.958 |         1.28x |
| Wado (wasmtime) | 123.87 M nodes/s |  26.013 |         0.55x |
| C (Node)        |  88.11 M nodes/s |  36.571 |         0.78x |
| Rust (Node)     |  73.38 M nodes/s |  43.909 |         0.93x |
| Wado (Node)     | 110.96 M nodes/s |  29.040 |         0.62x |

C calls `malloc` and `free` per node, Rust allocates a `Box` and drops it: glibc
natively, wasi-libc's dlmalloc and Rust's dlmalloc in Wasm. Wado allocates on
the WasmGC heap, and frees nothing itself.

#### Observed

wasmtime's trace log (`WASMTIME_LOG=wasmtime::runtime::vm::gc=trace`) counts
76 collections in one run of the benchmark, each leaving 0.2 to 1.8 MiB live
of a heap that starts at 256 MiB, the size `wado run` sets. The log stamps each
collection's start and end: collecting took 2.8% of the time the log spans,
with the logging itself running. In another run, the resident memory peaks at
276 MiB, read from `/proc`.

Timed, the Wado row on wasmtime with three initial heap sizes, each time over C
(native)'s:

| Initial GC heap         |  Time |
| ----------------------- | ----: |
| 256 MiB, the Wado row's | 0.68x |
| 16 MiB                  | 0.57x |
| 1 MiB                   | 0.91x |

#### Not verified

- Why Wado is fastest. The expected reason: wasmtime's copying collector
  allocates by bumping a pointer and copies only what is live, so each
  collection touches about a megabyte, a node that died before it costs
  nothing to free, and collecting takes 3% of the time.
- Why a 16 MiB heap runs faster. A heap that fits in cache is the expected
  reason.

### Bytecode interpreter

A stack machine running a counted loop of 1,000,000 iterations, 17 instructions
each: one dispatch per instruction. Result: `2028822816`.

| Implementation               |        Throughput | ms/iter | vs C (native) |
| ---------------------------- | ----------------: | ------: | ------------: |
| C (native)                   | 928.10 M instrs/s |  18.317 |         1.00x |
| Rust (native)                | 812.00 M instrs/s |  20.936 |         1.14x |
| C (wasmtime)                 | 870.99 M instrs/s |  19.518 |         1.07x |
| Rust (wasmtime)              | 394.94 M instrs/s |  43.044 |         2.35x |
| Wado (wasmtime)              | 192.74 M instrs/s |  88.202 |         4.82x |
| Wado (wasmtime, LinearArray) | 714.47 M instrs/s |  23.794 |         1.30x |
| C (Node)                     | 439.80 M instrs/s |  38.654 |         2.11x |
| Rust (Node)                  | 688.87 M instrs/s |  24.678 |         1.35x |
| Wado (Node)                  | 671.54 M instrs/s |  25.315 |         1.38x |
| Wado (Node, LinearArray)     | 640.42 M instrs/s |  26.545 |         1.45x |

C dispatches with a `switch` on an `enum` field, Rust and Wado with a `match` on
an enum with payloads. Each instruction reads and writes a 256-slot stack.

#### Observed

Wado's program and stack are GC arrays, and its `variant` is a GC struct type
per case. In the WIR, the `match` tells the cases apart by one `ref.test` after
another. Timed on wasmtime, changing one thing at a time, each copy's time
over C (native)'s. The last column is the share of the gap between the first
row and the last that the row's change closes, from the first row for the
second and third, and from either of them for the fourth:

| Wado interpreter                                            | vs C (native) |                        Share of the gap |
| ----------------------------------------------------------- | ------------: | --------------------------------------: |
| The Wado row: `List` and `variant`                          |         4.78x |                                       — |
| Stack and registers in `LinearArray`, `unchecked`           |         3.33x |                                     40% |
| Instead, the program a `List` of `enum` opcode and argument |         3.73x |                                     29% |
| Both                                                        |         2.02x | 36% from the second, 47% from the third |
| Program in `LinearArray` too, `unchecked`                   |         1.13x |                                     24% |

The `enum` opcode beside its argument in a struct is the variant's case as a
tag field, which the `match` reads as an integer. Moving the stack out of a GC
array, and the program out of a GC array of structs, are array access; the
`enum` is dispatch.

In the WIR of the LinearArray row, each read of the program and each access to
the stack and registers tests its index. The indices are `pc`, `sp` and a
register number, which the program's data sets. Marking those accesses
`unchecked` brings it to the last row of the table.

Most of what those checks cost is not the tests. Timed on wasmtime, each time
over C (native)'s:

| LinearArray row                                                      | vs C (native) |
| -------------------------------------------------------------------- | ------------: |
| Checked, a failure reporting its message                             |         1.86x |
| Checked, a failure trapping without one (`-f bare-asserts`), the row |         1.34x |
| `unchecked`                                                          |         1.13x |

In the disassembly, a failing check's path builds its message, a `String` on
the GC heap, and calls the function that reports it, all inside the
interpreter's loop. With that path present, linear memory's base address is
spilled to the stack and loaded again for each access: the `ADD` instruction's
arm is about 19 machine instructions. Without the message it is 13, the base
held in a register, and `unchecked` 9.

In the WIR, Wado compiles each of these `match`es, on a `variant`, an `enum`
or an integer, to a chain of tests, one case after another; `match_to_switch`
makes a `br_table` only of a match covering 12 values or more, and this one
covers 10. In the disassembly, C's `switch` becomes a jump table. The first
table's last row ran with the chain in place.

Timed, a compiler with that minimum (`SWITCH_MIN_CASES`) lowered to 4, so these matches become
`br_table`s, against the chain. The interpreters' times are over C (native)'s;
the last column is the `br_table`'s time over the chain's:

| Ten-way `match`                                        | Chain | `br_table` | `br_table` / chain |
| ------------------------------------------------------ | ----: | ---------: | -----------------: |
| The interpreter, all `LinearArray`, `unchecked`        | 1.11x |      1.17x |              1.06x |
| The interpreter, a `List` of `enum` opcodes            | 3.76x |      3.40x |              0.90x |
| Over a million random opcodes, an arithmetic step each |     — |          — |              1.09x |
| Over opcodes in a cycle of ten                         |     — |          — |              0.89x |
| Over 4,096 random opcodes, repeated                    |     — |          — |              4.36x |

Timed, over 4,096 random opcodes repeated, each lowering's time over its own
over the cycle of ten:

| Ten-way `match` | Over the cycle |
| --------------- | -------------: |
| Chain           |          1.28x |
| `br_table`      |          6.24x |

Timed, Rust on wasmtime, each time over C (native)'s:

| Rust interpreter                                                                    | vs C (native) |
| ----------------------------------------------------------------------------------- | ------------: |
| The Rust (wasmtime) row                                                             |         2.34x |
| `#[inline(never)]` on the interpreter's function, so the harness does not inline it |         2.01x |
| That, and its indexing unchecked (`get_unchecked`)                                  |         1.13x |

Timed, the results table: on Node, the Wado row runs level with its
LinearArray row and with Rust, while C runs slower than on wasmtime.

#### Not verified

- Why the Wado row's GC arrays and `ref.test` chain cost little on Node and
  much on wasmtime: how V8 compiles them was not read.
- Why C runs slower on Node than on wasmtime, and Rust faster.

- Why the optimizer leaves the LinearArray row's checks. The expected reason:
  no loop bound holds `pc` or `sp` in range.
- Whether a failing check's path kept out of the loop, its message intact,
  would cost what `-f bare-asserts` does.
- Why the `br_table` slows over 4,096 opcodes repeated and the chain does not.
  The expected reason: the branch predictor learns the chain's branches, and
  not the `br_table`'s one indirect jump.
- Why inlining slows Rust's loop. In the disassembly of an earlier session, not
  read again, the inlined loop kept less in registers and spilled the stack's
  base, and each index check was a `br_if` out of the nested blocks of its
  `br_table`.

### Wado with a profile

The Wado rows above compile without a profile. C and Rust compile without one
too, so the rows compare as they are.

#### Observed

Timed: each Wado program given a `#[workload]` test, profiled with
`wado test --pgo`, and compiled with that profile and without it, the two
both arms on wasmtime with failure messages. The first two columns are times
over C (native)'s; the last is the time with the profile over the time
without:

| Program                     | Without | With a profile | With / without |
| --------------------------- | ------: | -------------: | -------------: |
| N-body                      |   1.30x |          1.37x |          1.05x |
| Fannkuch-redux              |   1.98x |          2.02x |          1.02x |
| Fannkuch-redux, LinearArray |   1.21x |          1.22x |          1.01x |
| Binary-trees                |   0.69x |          0.69x |          0.99x |
| Interpreter                 |   5.19x |          4.90x |          0.94x |
| Interpreter, LinearArray    |   1.89x |          2.37x |          1.25x |

The runs of binary-trees' arms differed by as much as 20%, the others' by
less. In the WIR of the interpreter's LinearArray row, the profile leaves
`LinearArray::filled`, which runs once, out of line: the stack's length reaches
the loop as a value rather than the constant 256, and each stack check compares
against it.

Timed on wasmtime, the interpreter's LinearArray row with its checks failing
in three ways, each time over C (native)'s:

| A failing check                                                          | vs C (native) |
| ------------------------------------------------------------------------ | ------------: |
| Traps without a call (`-f bare-asserts`), the row                        |         1.34x |
| Calls the function that reports the row's own message                    |         1.86x |
| Calls a function taking the index and the length, written in the program |         1.65x |
| The same with a `String` too                                             |         1.62x |

What the call takes does not decide its cost. In a trace of
`cold_outline` (`WADO_TRACE=cold_outline`), none of the interpreter's failure
paths is moved out of its function.

#### Not verified

- Why a call on a failing check's path, whatever it takes, costs what it does.
  Its arguments do not decide it.
- Whether the slower interpreter row is the length alone: the profile also
  marks other branches likely and unlikely.

## Summary

Each row's time over C (native)'s, from the results tables:

| Implementation               | N-body | Fannkuch-redux | Binary-trees | Interpreter |
| ---------------------------- | -----: | -------------: | -----------: | ----------: |
| C (native)                   |  1.00x |          1.00x |        1.00x |       1.00x |
| Rust (native)                |  0.65x |          1.20x |        0.96x |       1.14x |
| C (wasmtime)                 |  0.96x |          1.30x |        0.95x |       1.07x |
| Rust (wasmtime)              |  0.70x |          1.23x |        1.28x |       2.35x |
| Wado (wasmtime)              |  1.24x |          1.99x |        0.55x |       4.82x |
| Wado (wasmtime, LinearArray) |      — |          1.15x |            — |       1.30x |
| C (Node)                     |  1.01x |          1.81x |        0.78x |       2.11x |
| Rust (Node)                  |  0.70x |          1.26x |        0.93x |       1.35x |
| Wado (Node)                  |  1.03x |          1.14x |        0.62x |       1.38x |
| Wado (Node, LinearArray)     |      — |          1.08x |            — |       1.45x |

## Running

```sh
mise run benchmark-wasm-all             # every benchmark, from the repository root
mise run -C benchmark-wasm nbody        # one: nbody, fannkuch, binary-trees, interp
mise exec -- node benchmark/pick.ts run1.log run2.log run3.log   # best of three
```

`benchmark-wasm-all` first builds the wasmtime CLI from `vendor/wasmtime` and
installs jco. Running one benchmark alone needs both (`mise run build-wasmtime`,
`mise run jco-deps`).
Prerequisites: the system's `clang` (`/usr/bin/clang`, or `NATIVE_CC`), `rustc` with the `wasm32-wasip1` target, and wasi-sdk,
which `mise install` in this directory provides, and Node 26, whose stable JSPI
jco's output needs, which the repository's `mise.toml` pins: run `run.sh`
under `mise`. `WASMTIME_EXTRA_FLAGS` appends flags to every wasmtime row.
