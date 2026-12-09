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

A generated module may not import a URL, give an inline source, or include a
remote file.

A build resolves the graph, records it in the lock, and only then compiles.
`wado update` is the same resolution with the lock's pins released; it compiles
nothing.

A remote Kiln input stays outside this rule by design. Its pin covers the bytes
up to the extent the generator's probe reports, and only running the probe
gives that extent. The extent is part of the pin's content, not of the graph,
so a build records it while it compiles.

## Roadmap

1. The loader refuses, in a generated module, every import and clause the rules
   above forbid, with a diagnostic naming the generator that emitted it.
2. A build resolves its graph from the manifests and the module-graph walk, and
   writes the lock, before it compiles. A pin taken during the compile is a
   remote input's extent and nothing else.
3. `wado update` runs that resolution with the lock's pins released, and
   compiles no entry.
