import Translated.Traps

/-!
# Traps as `wado lean` translates them

`mise run translate` writes `Translated/Traps.lean` from `harness/traps.wado`,
whose functions trap before an effect the translation could reorder: a unit
payload, a binding before a panic, a guard, an array slot nothing was
written to, a block given back twice, and a byte of linear memory read before
it was written or after its block was given back, or written outside every
block. A value moved into a call is dropped there alone. These checks run the
translations and expect the trap, or its absence, that the Wado tests assert.
-/

open Translated

namespace TranslatedTraps

/-- The trap `f` stops at, or `none` where it answers. -/
def trap (f : Wado.M α) : Option Wado.Trap :=
  match Wado.run 10 f with
  | .ok _ => none
  | .error e => some e

#guard trap (wrap 0) == some .divideByZero
#guard trap (wrap 1) == none
#guard trap (stop 0) == some .divideByZero
#guard trap (stop 1) == some .panic
#guard (Wado.run 10 (pick 1 1)).toOption == some 1
#guard (Wado.run 10 (pick 0 0)).toOption == some 2
#guard trap (pick 1 0) == some .divideByZero
#guard trap (unset 0) == some .nullReference
#guard trap (unset 1) == some .outOfBounds
#guard (Wado.run 10 (written 7)).toOption == some 7
#guard trap (free 1) == none
#guard trap (free 2) == some .invalidFree
#guard trap grown == some .uninitialized
#guard trap freed == some .uninitialized
#guard trap scribbled == some .invalidWrite
#guard trap missized == some .invalidFree
#guard (Wado.run 10 kept).toOption == some 7
#guard (Wado.run 10 drops).toOption == some 1

end TranslatedTraps
