# Reviewing the Lean proofs

Lean's kernel checks every proof here, so a proof that builds is correct. What
the kernel cannot check is whether a theorem says what we wanted. Review the
statements, not the proofs.

## What to look for

- A theorem's statement says less than its docstring, the README or the pull
  request says. This is the most common defect. Read the claim, then the
  statement, and name the gap.
- A hypothesis that no real input satisfies. A theorem under an unsatisfiable
  hypothesis holds vacuously and proves nothing. For each hypothesis, ask
  whether the case the theorem is about meets it: the stdlib's real tables,
  inputs, sizes and bounds.
- A theorem about a copy of translated code rather than the translation
  itself. A copy proves nothing about the Wado build until a theorem ties it to
  `Translated/`. A change to the Wado source must break the proof.
- A model that differs from its specification: an RFC table or rule
  transcribed wrongly, or a model whose definition does not match what the
  docstring says it models.
- A gap in the axiom check. `check-axioms` fails on any declaration that
  depends on an axiom beyond Lean's standard ones (`propext`,
  `Classical.choice`, `Quot.sound`), as `sorry`, `native_decide` and
  `bv_decide` each do. It cannot catch two things: an axiom added to its
  `permitted` list, and a library of proofs left out of the `libraries` that
  `mise.toml`'s translate task builds, whose modules nothing in them imports.

## What to skip

- The steps of a proof: tactic choice, proof length, `simp` sets, heartbeat
  options. The kernel already accepted them.
- Style in a proof that does not change what any statement says.
