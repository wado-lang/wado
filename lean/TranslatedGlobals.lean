import Translated.Globals

/-!
# Global initializers as `wado lean` translates them

`mise run translate` writes `Translated/Globals.lean` from
`harness/globals.wado`, whose globals have initializers that trap. Wasm runs
them before the entry point, so a call traps even where it writes a global and
never reads it, or reads one only on a branch it does not take. These checks
run each translation after `init`, as the Wado tests run the Wasm build.
-/

open Translated

namespace TranslatedGlobals

def trap (f : Wado.M α) : Option Wado.Trap :=
  match Wado.run 100 (init *> f) with
  | .ok _ => none
  | .error e => some e

#guard trap write == some .panic
#guard trap (branch false) == some .panic

end TranslatedGlobals
