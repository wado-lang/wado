import Translated.Traps

/-!
# Traps as `wado lean` translates them

`mise run translate` writes `Translated/Traps.lean` from `harness/traps.wado`,
whose functions trap before an effect the translation could reorder: a unit
payload, a binding before a panic, a guard, an array slot nothing was
written to, a block given back twice or with its allocator's record
overwritten, and a byte of linear memory read before it was written or after
its block was given back or grown into another. A grown block keeps what the
old one held. A value moved into a call is dropped there alone.
These checks run the translations, over the freelist allocator, and expect the
trap, or its absence, that the Wado tests assert, with two kinds of exception.
`grown 1`, `moved`, `freed` and `overread` read a byte the program did not
write, which
Wasm reads and the model traps on, so no Wado test states them. `missized`
answers: the freelist allocator reads a block's size from its own record, so
the block after it keeps what it holds, and the Wado test runs under the debug
allocator, which fills the size it is told.
-/

open Translated

namespace TranslatedTraps

/-- The trap `f` stops at, or `none` where it answers. -/
def trap (f : Wado.M α) : Option Wado.Trap :=
  match Wado.run 100 (init *> f) with
  | .ok _ => none
  | .error e => some e

/-- What `f` answers, or `none` where it traps. -/
def answer (f : Wado.M α) : Option α := (Wado.run 100 (init *> f)).toOption

#guard trap (wrap 0) == some .divideByZero
#guard trap (wrap 1) == none
#guard trap (stop 0) == some .divideByZero
#guard trap (stop 1) == some .panic
#guard answer (pick 1 1) == some 1
#guard answer (pick 0 0) == some 2
#guard trap (pick 1 0) == some .divideByZero
#guard trap (unset 0) == some .nullReference
#guard trap (unset 1) == some .outOfBounds
#guard answer (written 7) == some 7
#guard trap (free 1) == none
#guard trap (free 2) == some .unreachable
#guard answer (grown 0) == some 7
#guard trap (grown 1) == some .uninitialized
#guard trap moved == some .uninitialized
#guard trap freed == some .uninitialized
#guard trap overread == some .uninitialized
#guard trap scribbled == some .unreachable
#guard trap (nested 0) == some .panic
#guard trap (nested 1) == some .unreachable
#guard answer missized == some 9
#guard answer kept == some 7
#guard answer drops == some 1

end TranslatedTraps
