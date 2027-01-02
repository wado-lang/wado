# WEP: The Lowered Standard Library

Status: adopted. Steps 1 and 2 of the [roadmap](#roadmap) are implemented.

## Context

Every compile synthesizes, monomorphizes and lowers the standard library
functions its program reaches. A one-line test reaches 122 of them and holds
four of its own. [WEP: Layered Indexes](./wep-2026-12-30-layered-indexes.md)
stops at elaboration: each phase after it starts over.

The table counts the instructions one more file adds to a `wado test` run. The
first file is `test { assert 1 + 1 == 2; }`. The second serializes a struct with
`core:json`. The count is
`valgrind --tool=callgrind wado test -p 1 -O0 --no-cache --no-run` over several
such files, less the same over fewer, divided by the difference. Both tables
were taken before step 1.

| Phase                        | One line | `core:json` |
| ---------------------------- | -------: | ----------: |
| Synthesis                    |    31.4M |       56.6M |
| Monomorphization             |    27.3M |       73.3M |
| Erasure                      |     5.7M |        8.7M |
| Lowering, its check included |    71.8M |      216.3M |
| The four together            |   136.2M |      354.9M |
| Front end                    |    27.1M |       47.0M |
| Optimizer                    |    21.1M |       52.4M |
| WIR                          |    10.2M |       26.5M |
| The rest                     |    36.6M |       72.0M |
| The whole file               |   231.2M |      552.8M |

The four phases make mostly the same functions each time. The next table
compares what `wado dump -O0 --nir-lowered` prints for 389 e2e fixtures, picked
at random. A function is compared as text, with the entry module's path
replaced by one name.

| Question                                                        | Answer |
| --------------------------------------------------------------- | -----: |
| Lowered lines that are the standard library's, median program   |    93% |
| Uses of a standard library function whose body is the usual one |  99.4% |
| Standard library lines that its non-generic functions reach     |    92% |

With the names of step 1, the second row is over 99.99%, taken over 342 fixtures.
The one reason left for a body to differ is an effect handler, which the
functions beneath take as an argument.

## Decision

The standard library's layer also holds its functions lowered. A compile lowers
its own functions and calls the ones beneath. The program is then a stack of
layers in every phase up to the optimizer.

### What the Layer Holds

- Each non-generic function of the layer's modules, lowered, and each instance
  those functions reach.
- The templates, with synthesis done. A program instantiates
  `List<T>` over a type of its own from the template.
- What lowering found out about each function it holds: what the call returns,
  keeps, writes and hands out.

An instance over the layer's own types that only a program asks for, such as
`HashMap<String, i64>`, is not in the layer. The compile makes it, as it does
now. The layer's content follows from the standard library alone, never from the
programs a thread compiled before.

### Which Facts Hold

The two kinds of facts in Layered Indexes divide this work as well.

- A fact found by following calls down holds in the layer. What a function
  returns, keeps and writes depends on its body and on what it calls, and both
  lie beneath.
- A fact found by looking for who refers here does not. The functions a function
  value may run, and the fields some reference observes, gain answers when the
  program adds a closure or a reference.

A function whose lowering read a fact of the second kind is marked with what it
read. The compile lowers it anew if the program adds to that fact, along with
each function whose own facts then change. Otherwise the layer's body stands.

### Handlers

A program that installs an effect handler changes the functions that take the
handlers as an argument, and every function that holds or calls a function
value. The compile lowers those anew. A program with no handler, nearly every
test, lowers none for this reason.

### Names

A synthesized function belongs to the module of the type or the interface it is
made for, never to the entry module. One made for a type no module declares,
such as `i64`, belongs to the prelude. A closure is numbered within the function
that holds it. A generic builtin is one function, and each call states its type
arguments. The layer needs all of these, and they are right without it: the name
of a function should not depend on which program calls it.

### Changing a Lowered Function

A layer's function is shared and immutable. The optimizer copies one before it
first changes it. At `-O0` only the removal of dead code runs, so few are
copied. At `-O2` the inliner and the fixed point rewrite most of them, and the
saving is what lowering cost, less the copies.

### When the Layer Is Built

Lowering all that the standard library's non-generic functions reach costs more
than one compile saves. A thread builds the layer for its second program, as it
does a dependency snapshot. A one-shot `wado compile` never builds it.

What changes the lowered form is part of what a layer is built for: whether
contracts are checked, what coverage measures and which profile applies.

### Order

The layer's functions come first, whether the layer serves them or the compile
makes them. The output is therefore the same with and without it. The test is to
compile each fixture both ways and compare the bytes.

### Alternatives

- Keep only synthesis in the snapshot. A program holds few of the standard
  library's types, and synthesis derives impls for those alone. Copying them from
  the snapshot would cost about what deriving them does.
- Keep each instance a compile makes, for the next compile on the thread. It
  also serves an instance only programs ask for. What a compile does then
  depends on the compiles before it, and a layer beneath would grow while
  others stand on it.
- Compile the standard library to a Wasm module of its own and link it. The
  optimizer could no longer inline it or specialize it for a program.
- Make the four phases faster. It removes a constant factor, and the cost still
  grows with the standard library a program reaches.

## Roadmap

Each step stands alone, and each is measured before the next starts.

1. Name each function as § Names says. Done.
2. Synthesize reflection, `Inspect` and `Display` only for the types the program
   holds. Done.
3. Layer the type table, so that a type beneath is erased once and an id means
   the same type in both layers.
4. Hold the monomorphized functions in the layer, with the impls derived for the
   types they hold, and their drops.
5. Hold the lowered functions and their facts in the layer, and mark the ones a
   program can change.

## Known Gaps

- The 92% is an estimate. It follows the calls printed in the 389 dumps, so it
  sees no function that none of them reached.
- The cost of building the layer, in time and in memory for each thread, is not
  measured. Step 4 measures it.
- The optimizer and the WIR build still visit every function a program reaches.
- A dependency package gets no lowered layer.
