# Diagnostics Judge the Source as Written

## Context

The checks that can refuse a program ran on what the pipeline still held when
it reached them. Monomorphization kept only what an entry point reaches, and
lowering pruned again, so an error in code nothing called went unreported. A
cycle among global initializers nothing read compiled, and so did a write
through a detached `&mut` in an uncalled function. The answer also moved with
the world: `wado test` does not root `run`, so a cycle `run` reads went
unreported there while `wado compile` refused it.

## Decision

Whether a diagnostic is reported never depends on what reaches the code or on
the optimization level. A remark is not a diagnostic: it hints at what the
optimizer did, not at whether the program is correct.

A compilation judges every function and global of its entry module, called or
not, and what that module reaches. Monomorphization roots every body of the
entry module, liveness emits it without counting that as a use, so `dead_code`
still reports it, and the sub-passes of lowering that can refuse a program run
ahead of the prune.

`wado test` enters every file of a package, so it judges the package. A file
without a `test` block runs nothing, so it is compiled at `-O0` and its
component is discarded. The optimizer then removes only dead items, the least
any level removes, so the level costs no diagnostic.

## Known gaps

- A generic body is judged once per instance the program makes of it, so one
  never instantiated is judged only as far as its declared bounds allow.
- Some errors are found only once the program is optimized: a trait bound the
  earlier checks let through, a `#[cm]` member no import binds, and those about
  the imports a component plans (`unportable_import`, an import only the test
  world links, a Kiln generator's forbidden imports). Code the optimizer
  removes escapes them.
