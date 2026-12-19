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

A generic body is judged once, as its template is written, whether or not the
program instantiates it. A dispatch through a bound is read as the trait
declares it: each impl the author wrote is judged as its own declaration. What
an impl the author did not write brings in, once a type argument selects it, is
charged to the function that writes that type argument. An instance is not
judged apart from its template, so an error in a generic body is reported once,
at its declaration.

## Roadmap

1. `WORLD_IMPORT` judges each template, and charges what a type argument
   selects to the function writing it. Finished when a generic function that
   nothing instantiates is refused for what its body reaches.
2. `expanding_recursion` judges the templates' call graph. Finished when a
   generic function whose instances would never end is refused though nothing
   calls it.

## Known gaps

- A diagnostic whose answer depends on the type arguments is judged per
  instance, so a generic body never instantiated escapes it:
  `outranked_disagreement`, a `#[cm]` call's payload, a literal pattern over a
  newtype, `stale_reference`, and a detached `&mut` written back. So does an
  import an impl the author did not write brings in where the type argument
  selecting it is itself a type parameter of a function nothing instantiates.
- Some errors are found only once the program is optimized: a trait bound the
  earlier checks let through, a `#[cm]` member no import binds, and
  `unportable_import`, about the imports a component plans. Code the optimizer
  removes escapes them.
