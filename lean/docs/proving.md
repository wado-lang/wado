# Proving in lean/

Where Lean stalls on the definitions and proofs here, and what gets past it.

## Speed of compiled code

A faster form must compute what the slow one does. Either it is equal on every
input, as `x * 2` is to `x <<< 1`, or it is a second definition proved equal to
the first, as `crcTable` is.

- `Nat`'s `<<<`, `>>>` and `^` call GMP even on small values. Write `x * 2`
  for `x <<< 1` and `x / 2` for `x >>> 1`; otherwise use `UInt8` and `UInt32`
  operations. Those wrap where `Nat` does not, so the values must fit.
- A monad stack such as the spec's `ReaderT` over `EStateM` allocates on every bind. A specification
  keeps it for readability, and a fast version is a second definition.

## Elaboration

- A proof that meets `Array.ofFn` at a literal size unfolds it element by
  element and exceeds the maximum recursion depth. Build a table a proof reads
  with the size as a variable.
- `decide` over a table of a few hundred entries exceeds the maximum recursion
  depth in the elaborator. `decide +kernel` checks it in the kernel.

## Proofs

- Write a definition that proofs index into with `List.map`, `filter` and
  `flatMap` over `List.range`, not `foldl` with `Array.modify` or `push`.
  `simp` closes `getElem` goals about the first form.
- Unfold a function defined by well-founded recursion with `rw [f]`. `simp` with
  its equation lemma loops.
- Step through the spec's `Dec` with its run lemmas, `Zlib.Dec.bind_run` and
  the rest in `Zlib/Inflate.lean`, which `simp` uses unasked. A translation's
  `Wado.M` has none: `simp` unfolds its steps only when given the instance
  definitions: `bind`, `StateT.bind`, `ReaderT.bind`, `Except.bind`, `pure`,
  `StateT.pure`, `ReaderT.pure` and `Except.pure`, and where the step reads
  the state, `get`, `getThe`, `MonadStateOf.get` and `StateT.get`.
- Prove a loop that counts from 0 to `N` with `count_loop_spec` in
  `Wado/VC.lean`: give the invariant, run `vcgen` over the body with the
  callees' specs, and close what is left with `wado_vc`. A callee's spec comes
  from its contract through `at_spec`, or `at_spec_succ` for a global. `vcgen` is experimental in this
  toolchain, so a file that runs it sets `experimental.vcgen`.
- A triple turns into `Returns` only for a value named in advance, since
  `Returns` asks for one value from every memory. State the value, as a
  `foldTo` over the loop's range for a loop.
