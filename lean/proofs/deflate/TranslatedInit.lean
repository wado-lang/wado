import TranslatedFixedBlock
import TranslatedCrc32

/-!
# The globals' initializers return
-/

open Wado Translated Zlib TranslatedStep TranslatedCrc32 TranslatedCodeTables TranslatedFixedBlock

namespace TranslatedInit

/-- `init` returns and leaves memory as it was. -/
theorem init_returns (F : Nat) (hF : 650 ≤ F) : Returns F init () := by
  obtain ⟨_, hlt, -⟩ := fixed_ltree_ok F hF (fun _ => True)
  obtain ⟨_, hdt, -⟩ := fixed_dtree_ok F hF (fun _ => True)
  simp only [init, «core:deflate/ENOUGH», «core:deflate/$init$ENOUGH», «core:deflate/ENOUGH_LENS», «core:deflate/ENOUGH_DISTS»,
    «core:deflate/CODE_LENGTH_ORDER», «core:deflate/$init$CODE_LENGTH_ORDER», «core:deflate/CRC_TABLE», «core:deflate/$init$CRC_TABLE»,
    «core:deflate/LENGTH_EXTRA», «core:deflate/$init$LENGTH_EXTRA», «core:deflate/DIST_EXTRA», «core:deflate/$init$DIST_EXTRA»,
    «core:deflate/LENGTH_BASE», «core:deflate/$init$LENGTH_BASE», «core:deflate/DIST_BASE», «core:deflate/$init$DIST_BASE»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/From<Array<i32>>::from»,
    Builtin.array_len, pure_bind]
  refine Returns.bind (table_returns F (by omega) _) ?_
  refine Returns.bind (fixed_lit_lengths_ok F (by omega) _) (Returns.bind hlt ?_)
  refine Returns.bind (fixed_dist_lengths_ok F (by omega) _) (Returns.bind hdt ?_)
  refine Returns.bind (length_codes_ok F (by omega) _) ?_
  exact Returns.bind (dist_codes_ok F (by omega) _) (Returns.pure _ _ _)

end TranslatedInit
