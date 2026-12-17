import Translated.Loops

/-!
# Loops as `wado lean` translates them

`mise run translate` writes `Translated/Loops.lean` from `harness/loops.wado`,
whose functions leave their loops by `return`, by a `break` past two loops and
by `continue`, and a `match` through a nested pattern. These checks run the
translations on the inputs the Wado tests use, and expect what those tests
assert. The translations define the same
`core:prelude` functions as `Translated/Deflate.lean`, so the two are checked in
separate files.
-/

open Translated

namespace TranslatedLoops

def list (xs : List Int32) : «core:prelude/list.wado/List<i32>» :=
  ⟨xs.toArray, Int32.ofNat xs.length⟩

def run (f : Wado.M α) : Option α := (Wado.run 100 (init *> f)).toOption

#guard run (find (list [3, 1, 4]) 4) == some 2
#guard run (find (list [3, 1, 4]) 5) == some (-1)
#guard run (factor 35) == some (5, 7)
#guard run (factor 13) == some (0, 0)
#guard run (odd_sum 10) == some 25
#guard run (even 4) == some 4
#guard run (even 3) == some (-1)

/-- A loop that needs more passes than the fuel traps rather than answering.
The kernel unfolds `Wado.loopN` to see it. -/
example : Wado.run 5 (init *> odd_sum 10) = .error .outOfFuel := rfl

end TranslatedLoops
