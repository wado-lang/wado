import Translated.Cells

/-!
# `Shared` cells as `wado lean` translates them

`mise run translate` writes `Translated/Cells.lean` from `harness/cells.wado`,
whose functions write a cell through one copy of it and read it through
another, and lower a list into a `ListView`, whose cell marks it dropped. These
checks run each translation and expect what the Wado tests assert.
-/

open Translated

namespace TranslatedCells

def result (f : Wado.M α) : Option α := (Wado.run 100 (init *> f)).toOption

#guard result (counted 3) == some 3
#guard result flagged == some true
#guard result apart == some 1102
#guard result listed == some 5
#guard result viewed == some 12

end TranslatedCells
