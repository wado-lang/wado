# lean

Lean 4 models and proofs. [README.md](./README.md) says what is proved and how
fast the models run, [REVIEW.md](./REVIEW.md) what a review checks, and
[docs/proving.md](./docs/proving.md) where Lean stalls here and what gets past
it.

## Goals

- Build toward translation validation: a check, per build, that the Wasm build
  does what the translation does. Until it exists, the agreement
  [the README](./README.md#translations) states is assumed. Keep each
  translation one the check could hold to the Wasm build, and state each
  result about the build on what it exports, with hypotheses on the inputs and
  the agreement's conditions alone. A lemma about a function the build keeps
  internal is a step toward such a result, not one.
- Let the code under proof change: a theorem states what a function does,
  never how, so a rewrite that keeps the behaviour breaks only the proofs of
  the functions it touched.

## Translations

- A translation does what Wado does. Where the two differ, change the
  translation, as far as Lean can express what Wado does. Take the difference
  to the user where it cannot, or where what Wado does is unclear: the
  specification and the Wasm build disagree, or either looks wrong.
- What `wado lean` does is translating, never transpiling.

## Proofs

- A proof opens the body of a translated function only where it states that
  function's contract; a proof about a caller uses the callee's contract. A
  body of one expression is exempt, since its contract would restate it.
- A table transcribed from an RFC gets a theorem that restates what the RFC
  says of it. The theorem names the definition the decoder reads, not a copy,
  and pins every entry: coverage alone let two rows trade ranges.
- A proof unfolds a default argument's holder through the `wado_default` simp
  set, never by its name, which records the default's line and column.
- A proof uses no `sorry`, `native_decide` or `bv_decide`: each adds an axiom
  beyond Lean's standard three, which `check-axioms` refuses.

## Workflow

- After changing a definition the oracle runs, run
  `mise run lean-oracle-deflate` and refresh the speed table in the README.
- After changing `Wado/Prelude.lean` or `wado-compiler/src/lean.rs`, run
  `mise run lean-translate`.
- `lake env lean <file>` reads the `.olean` files of the modules it imports, so
  run `lake build` after editing one.
- A pull request's CI runs no Lean, and does not start to: the nightly `Lean`
  workflow does. A broken proof is found and fixed within a day, and does not
  mean a broken Wado, so a gate on every pull request would cost more than it
  saves.
