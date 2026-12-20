# lean

Lean 4 models and proofs. [README.md](./README.md) says what is proved and how
fast the models run. [REVIEW.md](./REVIEW.md) says what a review checks: the
statements, not the proofs.

## Rules

- Develop `lean/` for translation validation: a check, per build, that the
  Wasm build does what the translation does. Until that check exists, the
  agreement below is assumed. Keep each translation and each theorem so that
  the check would carry it to the Wasm build: a theorem is about what the build
  exports, and assumes nothing beyond the agreement's conditions.
- After changing a definition the oracle runs, run
  `mise run lean-zlib-check` and refresh the speed table in the README.
- After changing `Wado/Prelude.lean` or `wado-compiler/src/lean.rs`, run
  `mise run lean-translate`. A pull request's CI runs no Lean; the nightly
  `Lean` workflow does.
- A proof unfolds a default argument's holder through the `wado_default` simp
  set, never by its name, which records the default's line and column.
- A translation does what Wado does. Where the two differ, change the
  translation, as far as Lean can express what Wado does. Take the difference
  to the user instead where Lean cannot, or where what Wado does is unclear:
  the specification and the Wasm build disagree, or either looks wrong. Either
  can be the one at fault, and both can be.
- Wado offers no way to handle a trap: like C's `abort`, a trap happens only
  on a bug. A translation therefore traps wherever the Wasm build does, so a
  proof that it never traps covers the Wasm build. It may trap where Wasm does
  not, and `Wado/Prelude.lean` says where. The `Trap` kind is a label for
  debugging, not part of that agreement. The agreement holds for a build and a
  run that meet each of these:
  - The build selects the allocator `wado lean` translated, and checks the
    contracts of `vouched` calls only if `wado lean` was given
    `-f contract-checks`.
  - The build calls no embedded Wasm asset, whose pages would move the heap.
  - The run starts from a fresh instance, in which nothing has allocated, not
    even a host lifting an argument.
  - The translation's `init` runs before the function, and every initializer
    it leaves out returns without reaching linear memory or a mutable global,
    as a translated one must. Wasm runs the initializer of every global the
    build keeps before an export; `init` runs those of the globals the
    translated functions reach. An initializer performs no effect, so one
    that returns and reaches neither leaves the state as it found it.
  - The host refuses nothing Wasm allows: memory to 4 GiB, GC objects, and the
    call stack the program's call graph needs.
  - `wado lean`'s check for a `&` held across a write to its place, a
    syntactic analysis in `wado-compiler/src/lean.rs`, refuses every such
    program. A translation holds the value the place had when the `&` was
    taken; the README's roadmap is to translate the `&` instead.
- What `wado lean` does is called translating. Transpiling would say its output
  runs in place of the Wasm build; it is a model to prove things about.
  Extraction, in Lean and Rocq, goes the other way: from proved definitions to
  code that runs.
- `lake env lean <file>` reads the `.olean` files `lake build` wrote for the
  modules it imports. Run `lake build` after editing an imported module, or the
  check reports names that are stale or unknown.
- A table transcribed from an RFC gets a theorem that restates what the RFC
  says of it, as `lengthRows_cover` and `fixed_lit_codes` do, so a
  transcription the RFC disagrees with fails to build. The theorem names the
  definition the decoder reads, not a copy, and pins every entry: coverage
  alone let two rows trade ranges.
- A proof uses no `sorry`, `native_decide` or `bv_decide`: each adds an axiom
  beyond Lean's standard three, which `check-axioms` refuses.

## Speed of compiled code

- `Nat`'s `<<<`, `>>>` and `^` call GMP even on small values. Write `* 2`, or
  use `UInt8` and `UInt32` operations.
- A `ReaderT`/`StateT`/`Except` stack allocates on every bind. A specification
  keeps it for readability. A fast version is a second definition, proved equal
  to the first, as `crcTable` is.

## Elaboration

- A proof that meets `Array.ofFn` at a literal size unfolds it
  element by element and exceeds the maximum recursion depth. Build a table a
  proof reads with the size as a variable, as `tabulate` in `Checksum.lean`
  does.
- `decide` over a table of a few hundred entries exceeds the maximum recursion
  depth in the elaborator. `decide +kernel` checks it in the kernel, as
  `fixed_lit_codes` does.
- `Nat` and `UInt32` operands do not mix in `^^^` without a type annotation.
  Annotate where the operands are bound.
- `termination_by` must see the measure decrease. Put the recursive call inside
  the `if` whose condition bounds it: `if len ≤ maxBits then … else throw`.

## Proofs

- `omega` uses only named hypotheses in the context. Name every one it needs,
  including the antecedents of a `∀ … → …` you introduce.
- Write a definition that proofs index into with `List.map`, `filter` and
  `flatMap` over `List.range`, not `foldl` with `Array.modify` or `push`.
  `simp` closes `getElem` goals about the first form. `Huffman.ofLengths` was
  rewritten for this reason.
- Unfold a function defined by well-founded recursion with `rw [f]`. `simp` with
  its equation lemma loops.
- `simp` unfolds a monadic step only when given the instance definitions. Copy
  the list from `bit_run` in `Canonical.lean`.
- `rw` fails with "motive is not type correct" when an index's bound proof
  depends on the value it rewrites. Take the value as a variable with an
  equation before obtaining the fact that depends on it.
