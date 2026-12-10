# The Dependency Graph Is Known Before Any Generator Runs

## Context

`wado update` resolves the lock scope's manifests, writes the lock, and then
compiles every entry of every member, so that what only a build reaches is
recorded as a build records it: a remote module, a package no manifest
declares, a dependency's generator. A build does the same while it compiles.
The two commands share no resolution step, and each pin that a compile
discovers needs a write of its own to the lock.

Most of what a compile discovers is visible without compiling. A `use` names
its module by a string literal, and `harvest_module_graph` walks those literals
through the module graph, remote modules and source dependencies included,
without type-checking anything.

The walk cannot see one kind of module: a generated one. It reads only the
`use` declarations with neither `generator` nor `type`, so a generated module's
own imports are first resolved by the loader during the compile. Nothing
restricts them. A generator can emit a remote import, an inline source, or a
clause naming a generator no manifest declares, and the build learns of it
only after running the generator.

Cargo shows the target. `cargo build` writes `Cargo.lock` too, but only after it
has resolved the whole graph from the manifests, and before it compiles
anything. A build script cannot add a dependency.

## Decision

The dependency graph is a function of the manifests and the `use` and
`#include` literals of the modules the build reaches. Running a generator never
adds to it.

A generated module may import:

- another file of the same generator's output;
- a `core:` or `wasi:` module;
- a package the consumer declares under `[dependencies]`.

It may also write a `with { generator }` clause, provided that the clause names
its generator by a specifier the consumer declares under
`[build-dependencies]`, and that every input of the clause is a local file or a
file of the same output. Each module that clause generates is held to these
same rules, so the graph stays closed however deep the generators nest.

A generated module may not import a URL or give an inline source. It cannot
include a remote file either, since an include path names a remote file only
from a remote module.

A module is generated when a Kiln redirect reached it and it opens with the
`#![generated]` header Kiln requires of every output file. The header names the
generator a diagnostic reports.

A build resolves the graph, records it in the lock, and only then compiles.
`wado update` is the same resolution with the lock's pins released; it compiles
nothing.

A remote Kiln input stays outside this rule by design. Its pin covers the bytes
up to the extent the generator's probe reports, and only running the probe
gives that extent. The extent is part of the pin's content, not of the graph,
so a build records it as its generators run, which is still before it compiles.

The walk reads every file the compile will: each module, each remote Wasm asset
and each remote module's include. A `with { generator }` import leads it into
the module a generator wrote for it, so the build generates in rounds. Each
round walks from the entry into what the rounds before it wrote, and runs the
clauses that walk reached and no round has run: a clause generated code writes,
or one in a module only generated code imports. The rounds end when a walk
reaches no such clause. Generated code imports only packages a manifest
declares, so the rounds find modules and runs, never a package.

A chain of rounds that does not end is a generator's bug, so a build runs at
most 8 rounds and then reports the clauses still unrun. `--max-generator-rounds`
raises the bound for a chain meant to be deeper.

Once the rounds have run, a remote read that finds no pin is refused as a file
the walk missed: the compile never writes to the lock.

## Roadmap

- [x] The loader refuses, in a generated module, every import and clause the
  rules above forbid, with a diagnostic naming the generator that emitted
  it.
- [x] A `with { generator }` clause in generated code runs its generator, and
  the module-graph walk reaches what it generates.
- [x] A build resolves its graph from the manifests and the module-graph walk,
  and writes the lock, before it compiles. The compile takes no pin.
- [x] `wado update` runs that resolution with the lock's pins released, and
  compiles no entry.

## Known gaps

- A file outside the output that opens with a `#![generated]` header passes for
  part of the output: generated code may import it, and it is held to the rules
  above in its turn.
- An output file edited by hand to drop its header is no longer generated, so a
  redirect that reaches it directly holds it to no rule.
- A Wasm asset carries no header, so generated code may import one outside its
  output by a relative path.
- A source dependency that only generated code imports contributes no
  `with { generator }` clause of its own hand-written modules, so the compile
  reaching that clause fails with `KILN_NO_GENERATED_MODULE`. A hand-written
  import of the same dependency makes the build succeed.
