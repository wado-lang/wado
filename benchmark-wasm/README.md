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
language's Wasm row and its native row is Wasm, and for C the version of clang
too. Each Wasm row runs on two engines, wasmtime and Node's V8, so a gap between
the two is the engine, along with the differences of host that
[Method](#method) lists.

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
which `-f no-wide-arithmetic` keeps Wado from emitting. Each Wasm row's two
engines run one module, except Wado's, whose Node build leaves wide-arithmetic
out. Node runs with its defaults, and wasmtime with the flags below.

Every C row builds with clang, but not one version: 18 natively and 23 for
Wasm. Timed, each C module built by both on wasmtime, each time over C
(native)'s:

| C (wasmtime) | clang 23 | clang 18 |
| ------------ | -------: | -------: |
| N-body       |    0.82x |    0.90x |
| Fannkuch     |    1.22x |    1.40x |
| Binary-trees |    1.25x |    1.02x |
| Interpreter  |    1.25x |    1.36x |

Neither version runs ahead on every benchmark.

Wado keeps every check it cannot prove away; `-f bare-asserts` makes a failed
one trap without a message, as C's code gives none. A failed check's message is
built and reported by a call, and that call alone slows the loop around it,
which would measure the message rather than the check: the interpreter's
section shows by how much. No row uses a profile: `-f no-pgo` for Wado, whose
effect the section [Wado with a profile](#wado-with-a-profile) shows.

The LinearArray row is the Wado program with each `List` of numbers made a
`LinearArray`, which lives in linear memory, its index checks included. Where
the program uses what `LinearArray` lacks, that changes too: fannkuch fills its
first array by index, there being no `push`, and swaps through a temporary,
there being no swap by tuple assignment; its section times both on a `List`. A
linear array holds numbers only, so data that is not numbers becomes numbers:
the interpreter's program of `variant`s becomes two arrays, one of opcodes and
one of arguments, the fields of C's `Instr`, a change of dispatch its section
separates. N-body and binary-trees have no such row: N-body's bodies are
structs, and binary-trees measures the allocator itself.

Every wasmtime row runs on the `wasmtime` CLI, the version Wado embeds, under one
set of flags (`WASMTIME_FLAGS` in [`run.sh`](./run.sh)). Spectre mitigation is
off, as in `benchmark/`, since the native rows run unguarded. The GC settings
are those `wado run` uses and reach only Wado, the one row that allocates on the
GC heap. No row runs `wasm-opt`.

Each program times itself with one harness ([`common/`](./common/), and
`core:benchmark` for Wado): one warmup, then batches calibrated to about one
second. Each iteration is one call of the body that is not inlined into the
timing loop: the body's function is marked `BENCH_FN` in C and
`#[inline(never)]` in Wado, and Rust's harness calls the body through a function
marked `#[inline(never)]`. Each figure in a results table is the
best of three runs. `vs C (native)` is this row's time over C (native)'s
(below 1.00x = faster).

Each benchmark's prose is in two parts. Observed holds what was seen, each
sentence naming how: timed, read from the disassembly wasmtime emits
(`wasmtime objdump`), read from the code V8 emits
(`node --no-liftoff --print-wasm-code`), read from the WIR Wado emits
(`wado dump`), or read from a log. Not verified holds the explanations no
observation checked, and the questions left open.

A timed experiment in the prose, such as a changed copy of a program, is the
median of its rounds, each running every arm of the experiment once beside C
(native): six rounds for the copies in the sections of N-body, binary-trees and
the interpreter and for the profiles, three for the others. Its figure
is its time over C (native)'s in those rounds. The copies are not in this
directory. One arm's rounds differ by as much as a third, and the VM's speed
differs between days by as much as a quarter, so only figures from one session
compare.

### The harness on Node

V8 compiles each Wasm function first with Liftoff, its baseline compiler, and
compiles a function that runs much again with TurboFan, its optimizing
compiler. Timed on Node, three C programs with the body inlined into `main`, so
that the timing loop runs in one call, against the harness above, each time
over C (native)'s. N-body's was not timed this way:

| C (Node)     | Body inlined | Body called each iteration | Inlined, `--no-liftoff` | Called, `--no-liftoff` |
| ------------ | -----------: | -------------------------: | ----------------------: | ---------------------: |
| Fannkuch     |        1.76x |                      1.28x |                   1.14x |                  1.26x |
| Binary-trees |        0.80x |                      0.75x |                   0.97x |                  1.04x |
| Interpreter  |        2.53x |                      1.04x |                   1.15x |                  1.29x |

With `--trace-wasm-compilation-times`, the inlined interpreter's `main` is
compiled with TurboFan while it runs, and the batch after that runs as slow as
before.

#### Not verified

- Why V8 keeps running the inlined loop's Liftoff code once TurboFan has
  compiled it. The expected reason: V8 does not replace a Wasm function's code
  while a call of it is running.
- Why, under `--no-liftoff`, each program runs slower called each iteration
  than inlined, although one call per iteration of 20 ms or more costs too
  little to explain it.

## Results

### N-body

Five planets under gravity, 100,000 steps per iteration: scalar `f64`
arithmetic over a small array of structs. Result: `-0.169079859`.

| Implementation  |      Throughput | ms/iter | vs C (native) |
| --------------- | --------------: | ------: | ------------: |
| C (native)      | 16.93 M steps/s |   5.907 |         1.00x |
| Rust (native)   | 27.39 M steps/s |   3.650 |         0.62x |
| C (wasmtime)    | 17.14 M steps/s |   5.835 |         0.99x |
| Rust (wasmtime) | 23.52 M steps/s |   4.251 |         0.72x |
| Wado (wasmtime) | 12.31 M steps/s |   8.126 |         1.38x |
| C (Node)        | 16.38 M steps/s |   6.104 |         1.03x |
| Rust (Node)     | 25.89 M steps/s |   3.863 |         0.65x |
| Wado (Node)     | 17.80 M steps/s |   5.618 |         0.95x |

#### Observed

C and Rust both size the array at five bodies, a constant. In the disassembly
of Rust (wasmtime), the loop over steps holds all ten pairs, unrolled and computed
two at a time in SIMD (`f64x2`), and reads and writes no linear memory: the 35
numbers of the five bodies stay in registers and the native stack. In that of
C (wasmtime), `advance` is a loop over pairs, one at a time, over the bodies in
linear memory, with 38 memory accesses in its loops.

In LLVM's remarks (`-C remark=loop-unroll` for rustc, `-Rpass=loop-unroll`
for clang), rustc unrolls the loops over pairs
completely, and clang does not unroll `advance`'s two loops over pairs.

Timed, each copy's time over C (native)'s:

| Copy                                                                           |  Time |
| ------------------------------------------------------------------------------ | ----: |
| Rust (native), vectorization off (`-C no-vectorize-loops -C no-vectorize-slp`) | 0.73x |
| Rust (native), `bodies[i]` and `bodies[j]` in place of `split_at_mut`          | 0.64x |
| C (native), vectorization off                                                  | 0.87x |
| C (wasmtime), the count read at run time and vectorization off                 | 0.95x |

Rust without vectorization still runs ahead of C, and Rust indexing the array
runs as fast as the Rust row, so the borrow `split_at_mut` proves does not make
the difference.

Timed, C with `#pragma unroll` on `advance`'s loops over pairs, against Rust,
each time over C (native)'s:

| N-body                             | Native | wasmtime |
| ---------------------------------- | -----: | -------: |
| C, `#pragma unroll` on those loops |  0.53x |    0.68x |
| Rust                               |  0.60x |    0.66x |

Unrolled, C runs ahead of Rust natively and level with it on wasmtime.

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
| The five bodies taken out of the `List` once per step, the pairs unrolled, no `array.get` among them | 0.96x |
| The pairs unrolled, each still indexing the `List`, `bodies[0]` to `bodies[4]`                       | 0.96x |

In the WIR of the second, the optimizer reads each of the five bodies from the
`List` once per step, whatever the pairs index.

#### Not verified

- Whether the `array.get` of `bodies[j]` in each pair, rather than the loop
  around it, is what Wado pays. Both copies above remove the two together. The
  expected reason is the `array.get`, as C's code keeps its loop and runs as
  fast.
- Why clang does not unroll `advance`'s loops over pairs, and rustc does.

### Fannkuch-redux

Every permutation of 1..9, each flipped until 1 is first: small integer arrays
and short, data-dependent loops. Result: `8629 30`.

| Implementation               |      Throughput | ms/iter | vs C (native) |
| ---------------------------- | --------------: | ------: | ------------: |
| C (native)                   | 18.91 M perms/s |  19.192 |         1.00x |
| Rust (native)                | 16.24 M perms/s |  22.343 |         1.16x |
| C (wasmtime)                 | 15.69 M perms/s |  23.126 |         1.20x |
| Rust (wasmtime)              | 15.75 M perms/s |  23.036 |         1.20x |
| Wado (wasmtime)              |  9.74 M perms/s |  37.263 |         1.94x |
| Wado (wasmtime, LinearArray) | 18.83 M perms/s |  19.272 |         1.00x |
| C (Node)                     | 15.31 M perms/s |  23.705 |         1.24x |
| Rust (Node)                  | 14.98 M perms/s |  24.221 |         1.26x |
| Wado (Node)                  | 16.19 M perms/s |  22.419 |         1.17x |
| Wado (Node, LinearArray)     | 18.76 M perms/s |  19.346 |         1.01x |

#### Observed

Timed on wasmtime, each time over C (native)'s:

| Wado fannkuch                                                                       |  Time |
| ----------------------------------------------------------------------------------- | ----: |
| The Wado row                                                                        | 1.90x |
| `List`, filled by index and swapping through a temporary, as the LinearArray row is | 1.85x |
| The LinearArray row                                                                 | 1.10x |

The LinearArray row's two changes besides the arrays make little difference,
so on wasmtime the GC arrays are the Wado row's gap. On Node, the two Wado rows
run closer.

Read in the machine code of the Wado row, an `array.get` on each engine, from
a different loop on each:

| Engine   | Loop read                  | Instructions | What they do                                                                                                                                                                             |
| -------- | -------------------------- | -----------: | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| wasmtime | copies `perm1` into `perm` |     about 24 | reload the array from the stack, test it for null, load its length from the GC heap, test the index, compute the address in the GC heap with overflow tests; all of it in each iteration |
| V8       | swaps elements             |            3 | test the index (`cmp`, `jnc`), extend it, load; the length is held in a register, and the null test is outside the loop                                                                  |

In the disassembly of C (wasmtime), an access of linear memory is a plain load
or store, with no test: a guard region of virtual memory catches one out of
range.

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

Timed: built with `gcc -O3` (gcc 13), the C program ran natively 0.93x the
time of C (native), the clang build.

#### Not verified

- Whether each engine compiles the other's loop as it does its own. The two
  `array.get`s above come from different loops.
- Whether the cost of `array.get` is the whole gap between the Wado row on
  wasmtime and on Node.

### Binary-trees

Builds and walks one tree of depth 15, then many of depth 4 to 14 beside one
long-lived tree of depth 14: one allocation per node, most dying young.
Result: `3222190` nodes.

| Implementation  |       Throughput | ms/iter | vs C (native) |
| --------------- | ---------------: | ------: | ------------: |
| C (native)      |  66.07 M nodes/s |  48.766 |         1.00x |
| Rust (native)   |  61.25 M nodes/s |  52.611 |         1.08x |
| C (wasmtime)    |  52.81 M nodes/s |  61.015 |         1.25x |
| Rust (wasmtime) |  42.02 M nodes/s |  76.687 |         1.57x |
| Wado (wasmtime) | 109.75 M nodes/s |  29.358 |         0.60x |
| C (Node)        |  71.67 M nodes/s |  44.958 |         0.92x |
| Rust (Node)     |  57.59 M nodes/s |  55.953 |         1.15x |
| Wado (Node)     | 112.74 M nodes/s |  28.579 |         0.59x |

C calls `malloc` and `free` per node, Rust allocates a `Box` and drops it: glibc
natively, wasi-libc's dlmalloc and Rust's dlmalloc in Wasm. Wado allocates on
the WasmGC heap, and frees nothing itself.

#### Observed

In an earlier session, wasmtime's trace log
(`WASMTIME_LOG=wasmtime::runtime::vm::gc=trace`) showed each collection leaving
0.2 to 1.8 MiB live of a heap that starts at 256 MiB, the size `wado run` sets.
The log stamps each collection's start and end: collecting took 2.8% of the
time the log spans, with the logging itself running. The resident memory
peaked at 276 MiB, read from `/proc`.

Timed, the Wado row on wasmtime with three initial heap sizes, each time over C
(native)'s, and the collections the trace log counts in one run:

| Initial GC heap         |  Time | Collections |
| ----------------------- | ----: | ----------: |
| 256 MiB, the Wado row's | 0.63x |          38 |
| 16 MiB                  | 0.55x |         565 |
| 1 MiB                   | 0.82x |       1,121 |

16 MiB ran ahead of 256 MiB in each of the six rounds.

#### Not verified

- Why Wado is fastest. The expected reason: wasmtime's copying collector
  allocates by bumping a pointer and copies only what is live, so each
  collection touches about a megabyte, and a node that died before it costs
  nothing to free.
- Why a 16 MiB heap runs faster. A heap that fits in cache is the expected
  reason.
- Why Rust (wasmtime) runs behind C (wasmtime).

### Bytecode interpreter

A stack machine running a counted loop of 1,000,000 iterations, 17 instructions
each: one dispatch per instruction. Result: `2028822816`.

| Implementation               |        Throughput | ms/iter | vs C (native) |
| ---------------------------- | ----------------: | ------: | ------------: |
| C (native)                   | 811.07 M instrs/s |  20.960 |         1.00x |
| Rust (native)                | 779.26 M instrs/s |  21.816 |         1.04x |
| C (wasmtime)                 | 645.66 M instrs/s |  26.330 |         1.26x |
| Rust (wasmtime)              | 391.70 M instrs/s |  43.401 |         2.07x |
| Wado (wasmtime)              | 155.34 M instrs/s | 109.437 |         5.22x |
| Wado (wasmtime, LinearArray) | 637.50 M instrs/s |  26.666 |         1.27x |
| C (Node)                     | 729.14 M instrs/s |  23.315 |         1.11x |
| Rust (Node)                  | 584.75 M instrs/s |  29.072 |         1.39x |
| Wado (Node)                  | 604.38 M instrs/s |  28.128 |         1.34x |
| Wado (Node, LinearArray)     | 605.92 M instrs/s |  28.056 |         1.34x |

C dispatches with a `switch` on an `enum` field, Rust and Wado with a `match` on
an enum with payloads. Each instruction reads and writes a 256-slot stack.

#### Observed

Wado's program and stack are GC arrays, and its `variant` is a GC struct type
per case. In the WIR, the `match` tells the cases apart by one `ref.test` after
another. Read in the machine code, each `ref.test` of that chain:

| Engine   | Instructions | What they do                                                          |
| -------- | -----------: | --------------------------------------------------------------------- |
| wasmtime |      about 9 | load the type from the object's header again, then test it            |
| V8       |            2 | compare with memory and branch; the type is loaded once for the chain |

Timed on wasmtime, changing one thing at a time, each copy's time over C
(native)'s. The last column is the share of the gap between the first row and
the last that the row's change closes, from the first row for the second and
third, and from either of them for the fourth:

| Wado interpreter                                            | vs C (native) |                        Share of the gap |
| ----------------------------------------------------------- | ------------: | --------------------------------------: |
| The Wado row: `List` and `variant`                          |         4.93x |                                       — |
| Stack and registers in `LinearArray`, `unchecked`           |         3.43x |                                     40% |
| Instead, the program a `List` of `enum` opcode and argument |         3.83x |                                     29% |
| Both                                                        |         2.17x | 34% from the second, 44% from the third |
| Program in `LinearArray` too, `unchecked`                   |         1.17x |                                     27% |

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
| Checked, a failure reporting its message                             |         2.02x |
| Checked, a failure trapping without one (`-f bare-asserts`), the row |         1.26x |
| `unchecked`                                                          |         1.17x |

In the disassembly of an earlier session, a failing check's path builds its
message, a `String` on the GC heap, and calls the function that reports it, all
inside the interpreter's loop. With that path present, linear memory's base
address is spilled to the stack and loaded again for each access: the `ADD`
instruction's arm is about 19 machine instructions. Without the message it is
13, the base held in a register, and `unchecked` 9.

In the WIR, Wado compiles each of these `match`es, on a `variant`, an `enum`
or an integer, to a chain of tests, one case after another; `match_to_switch`
makes a `br_table` only of a match covering 12 values or more, and this one
covers 10. In the disassembly, C's `switch` becomes a jump table. The first
table's last row ran with the chain in place.

Timed, a compiler with that minimum (`SWITCH_MIN_CASES`) lowered to 4, so these
matches become `br_table`s, against the chain. The interpreters' times are over
C (native)'s; the last column is the `br_table`'s time over the chain's:

| Ten-way `match`                                        | Chain | `br_table` | `br_table` / chain |
| ------------------------------------------------------ | ----: | ---------: | -----------------: |
| The interpreter, all `LinearArray`, `unchecked`        | 1.16x |      1.19x |              1.03x |
| The interpreter, a `List` of `enum` opcodes            | 3.81x |      3.99x |              1.05x |
| Over a million random opcodes, an arithmetic step each |     — |          — |              1.14x |
| Over opcodes in a cycle of ten                         |     — |          — |              0.95x |
| Over 4,096 random opcodes, repeated                    |     — |          — |              4.57x |

Timed, over 4,096 random opcodes repeated, each lowering's time over its own
over the cycle of ten:

| Ten-way `match` | Over the cycle |
| --------------- | -------------: |
| Chain           |          1.22x |
| `br_table`      |          5.85x |

Timed, Rust on wasmtime, each time over C (native)'s:

| Rust interpreter                                                                           | vs C (native) |
| ------------------------------------------------------------------------------------------ | ------------: |
| The Rust (wasmtime) row                                                                    |         2.24x |
| `#[inline(never)]` on the interpreter's function, so the harness's call does not inline it |         1.89x |
| That, and its indexing unchecked (`get_unchecked`)                                         |         1.32x |

Timed, the results table: on Node, the Wado row runs level with its
LinearArray row and with Rust.

#### Not verified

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

Timed: each Wado program given a `#[workload]` test, profiled, and compiled
with that profile and without it, both arms on wasmtime with failure messages.
The workloads are `simulate(20000)`, `fannkuch(8)` (both rows),
`binary_trees(12)` and `execute(&program(100000))` (both rows). The arms of
both tables below are built in the program's directory, here the interpreter's
LinearArray row, and run on wasmtime with `run.sh`'s `WASMTIME_FLAGS`:

```sh
wado test --pgo interp_linear.wado        # writes pgo/default.pgo
wado compile -O2 -o with.wasm interp_linear.wado
wado compile -O2 -f no-pgo -o without.wasm interp_linear.wado
```

The first two columns are times over C (native)'s; the last is the time with
the profile over the time without:

| Program                     | Without | With a profile | With / without |
| --------------------------- | ------: | -------------: | -------------: |
| N-body                      |   1.45x |          1.26x |          0.87x |
| Fannkuch-redux              |   1.92x |          1.90x |          0.99x |
| Fannkuch-redux, LinearArray |   1.22x |          1.17x |          0.96x |
| Binary-trees                |   0.65x |          0.66x |          1.02x |
| Interpreter                 |   5.41x |          5.40x |          1.00x |
| Interpreter, LinearArray    |   1.82x |          2.59x |          1.42x |

The rounds of the N-body and interpreter arms differed by as much as half,
those of the others by less. In the WIR of the interpreter's LinearArray row,
the profile leaves `LinearArray::filled`, which runs once, out of line. The
call's result still says its length is the constant 256, so each stack check
compares against 256. In the Wasm, the interpreter's loop with the profile is
the loop without it, but for two branch hints.

Timed on wasmtime, the interpreter's LinearArray row with and without the
profile, its time in milliseconds per iteration, the median of six rounds:

| Interpreter, LinearArray | Branch hints read | Branch hints ignored (`-W branch-hinting=n`) |
| ------------------------ | ----------------: | -------------------------------------------: |
| Without a profile        |              48.4 |                                         45.5 |
| With a profile           |              60.0 |                                         59.1 |

Timed on wasmtime, the interpreter's LinearArray row with its checks failing
in three ways, each time over C (native)'s:

| A failing check                                                          | vs C (native) |
| ------------------------------------------------------------------------ | ------------: |
| Traps without a call (`-f bare-asserts`), the row                        |         1.26x |
| Calls the function that reports the row's own message                    |         2.02x |
| Calls a function taking the index and the length, written in the program |         1.72x |
| The same with a `String` too                                             |         1.66x |

What the call takes does not decide its cost. In a trace of
`cold_outline` (`WADO_TRACE=cold_outline`), none of the interpreter's failure
paths is moved out of its function.

#### Not verified

- Why a call on a failing check's path, whatever it takes, costs what it does.
  Its arguments do not decide it.
- Why the interpreter's LinearArray row runs slower with the profile. Its loop
  is the same Wasm but for two branch hints, and the gap stays with the hints
  ignored. The code around the loop and the function's locals differ, and
  wasmtime's machine code for the loop differs with them.

## Summary

Each row's time over C (native)'s, from the results tables:

| Implementation               | N-body | Fannkuch-redux | Binary-trees | Interpreter |
| ---------------------------- | -----: | -------------: | -----------: | ----------: |
| C (native)                   |  1.00x |          1.00x |        1.00x |       1.00x |
| Rust (native)                |  0.62x |          1.16x |        1.08x |       1.04x |
| C (wasmtime)                 |  0.99x |          1.20x |        1.25x |       1.26x |
| Rust (wasmtime)              |  0.72x |          1.20x |        1.57x |       2.07x |
| Wado (wasmtime)              |  1.38x |          1.94x |        0.60x |       5.22x |
| Wado (wasmtime, LinearArray) |      — |          1.00x |            — |       1.27x |
| C (Node)                     |  1.03x |          1.24x |        0.92x |       1.11x |
| Rust (Node)                  |  0.65x |          1.26x |        1.15x |       1.39x |
| Wado (Node)                  |  0.95x |          1.17x |        0.59x |       1.34x |
| Wado (Node, LinearArray)     |      — |          1.01x |            — |       1.34x |

## Running

```sh
mise run benchmark-wasm-all             # every benchmark, from the repository root
mise run -C benchmark-wasm nbody        # one: nbody, fannkuch, binary-trees, interp
mise exec -- node benchmark/pick.ts run1.log run2.log run3.log   # best of three
```

`benchmark-wasm-all` first builds the wasmtime CLI from `vendor/wasmtime` and
installs jco. Running one benchmark alone needs both (`mise run build-wasmtime`,
`mise run jco-deps`).

Prerequisites:

- the system's `clang` (`/usr/bin/clang`, or `NATIVE_CC`);
- `rustc` with the `wasm32-wasip1` target;
- wasi-sdk, which `mise install` in this directory provides;
- Node 26, whose stable JSPI jco's output needs, pinned by the repository's
  `mise.toml`.

Run `run.sh` under `mise`, so it finds wasi-sdk and Node.
`WASMTIME_EXTRA_FLAGS` appends flags to every wasmtime row.
