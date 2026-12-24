import TranslatedFixedBlock
import TranslatedCrc32

/-!
# The globals' initializers return
-/

open Wado Translated Zlib TranslatedStep TranslatedCrc32 TranslatedCodeTables TranslatedFixedBlock

namespace TranslatedInit

/-- `init` returns and leaves memory as it was. -/
theorem init_yields (F : Nat) (hF : 650 ≤ F) : Yields F init () := by
  obtain ⟨_, hlt, -⟩ := fixed_ltree_ok F hF (fun _ => True)
  obtain ⟨_, hdt, -⟩ := fixed_dtree_ok F hF (fun _ => True)
  simp only [init, «core:deflate/ENOUGH», «core:deflate/$init$ENOUGH», «core:deflate/ENOUGH_LENS», «core:deflate/ENOUGH_DISTS»,
    «core:deflate/CODE_LENGTH_ORDER», «core:deflate/$init$CODE_LENGTH_ORDER», «core:deflate/CRC_TABLE», «core:deflate/$init$CRC_TABLE»,
    «core:deflate/LENGTH_EXTRA», «core:deflate/$init$LENGTH_EXTRA», «core:deflate/DIST_EXTRA», «core:deflate/$init$DIST_EXTRA»,
    «core:deflate/LENGTH_BASE», «core:deflate/$init$LENGTH_BASE», «core:deflate/DIST_BASE», «core:deflate/$init$DIST_BASE»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2503>>::from»,
    Builtin.array_len, pure_bind]
  refine Yields.bind (table_yields F (by omega) _) ?_
  refine Yields.bind (fixed_lit_lengths_ok F (by omega) _) (Yields.bind hlt ?_)
  refine Yields.bind (fixed_dist_lengths_ok F (by omega) _) (Yields.bind hdt ?_)
  refine Yields.bind (length_codes_ok F (by omega) _) ?_
  exact Yields.bind (dist_codes_ok F (by omega) _) (Yields.pure _ _ _)

end TranslatedInit
