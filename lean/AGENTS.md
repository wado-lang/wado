# lean

Lean 4 models and proofs. [README.md](./README.md) says what is proved and how
fast the models run. [REVIEW.md](./REVIEW.md) says what a review checks: the
statements, not the proofs. [docs/proving.md](./docs/proving.md) says where Lean stalls
on the definitions and proofs here, and what gets past it.

## Rules

- Develop `lean/` for translation validation: a check, per build, that the
  Wasm build does what the translation does. Until that check exists, the
  agreement [the README](./README.md#translations) states is assumed. Keep each
  translation so that the check could hold it to the Wasm build, and state
  each result about the build so that the check would carry it there: on what
  the build exports, with hypotheses on the inputs and nothing else beyond the
  agreement's conditions. A lemma about a function the build keeps internal is
  a step toward such a result, not one.
- Prove so that the code under proof can change: a theorem states what a
  function does, never how, so a rewrite that keeps the behaviour breaks only
  the proofs inside the functions it touched. The contract rule below is how.
- A translation does what Wado does. Where the two differ, change the
  translation, as far as Lean can express what Wado does. Take the difference
  to the user instead where Lean cannot, or where what Wado does is unclear:
  the specification and the Wasm build disagree, or either looks wrong. Either
  can be the one at fault, and both can be.
- What `wado lean` does is translating, never transpiling.
- After changing a definition the oracle runs, run
  `mise run lean-oracle-deflate` and refresh the speed table in the README.
- After changing `Wado/Prelude.lean` or `wado-compiler/src/lean.rs`, run
  `mise run lean-translate`.
- A pull request's CI runs no Lean, and does not start to: the nightly `Lean`
  workflow does. A change that breaks a proof is found and fixed within a day,
  and a broken proof does not mean a broken Wado, so a gate on every pull
  request would cost more time than it saves.
- `lake env lean <file>` reads the `.olean` files `lake build` wrote for the
  modules it imports. Run `lake build` after editing an imported module, or the
  check reports names that are stale or unknown.
- A proof unfolds a default argument's holder through the `wado_default` simp
  set, never by its name, which records the default's line and column.
- A table transcribed from an RFC gets a theorem that restates what the RFC
  says of it, so a transcription the RFC disagrees with fails to build. The
  theorem names the definition the decoder reads, not a copy, and pins every
  entry: coverage alone let two rows trade ranges.
- A proof opens the body of a translated function only where it states that
  function's contract; a proof about a caller uses the callee's contract. So a
  change inside a function breaks its own theorems and no others. A body of
  one expression is exempt, since its contract would restate it.
- A proof uses no `sorry`, `native_decide` or `bv_decide`: each adds an axiom
  beyond Lean's standard three, which `check-axioms` refuses.
