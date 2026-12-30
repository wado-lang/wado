import TranslatedInflateWindow

/-!
# One call of `InflateStream::update`

A call lets the output grow by what it is asked for, then decodes its input in
pieces, each a `decode_piece` on a stream `Paused` between pieces.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateOutput TranslatedInflatePiece

namespace TranslatedInflateUpdate

/-- The bound `Output::allow` sets: what the output holds and `more` past it,
short of where the room for a symbol would pass `i32`. -/
def allowed (n more : Nat) : Nat := n + min more (2147483647 - 273 - n)

/-- `Output::allow` raises the bound the output may grow to, and keeps the rest. -/
theorem allow_ok (o : Output) (n more : Nat) (mem : Mem) (F : Nat) (hl : o.len = Int32.ofNat n)
    (hn : n + 273 < 2 ^ 31) (hm : more < 2 ^ 31) :
    «core:deflate/core:deflate/Output::allow» o (Int32.ofNat more) mem F =
      .ok (((), { o with max := Int32.ofNat (allowed n more) }), mem) := by
  have hmin : «core:prelude/numeric.wado/i32::min» (Int32.ofNat more) (Int32.ofNat (2147483647 - 273 - n)) =
      pure (Int32.ofNat (min more (2147483647 - 273 - n))) := by
    simp (disch := omega) only [«core:prelude/numeric.wado/i32::min», i32_lt]
    by_cases h : more < 2147483647 - 273 - n
    · simp only [h, decide_true, Builtin.select, ↓reduceIte, Nat.min_eq_left (Nat.le_of_lt h)]
    · simp only [h, decide_false, Builtin.select, Bool.false_eq_true, ↓reduceIte,
        Nat.min_eq_right (Nat.le_of_not_lt h)]
  simp (disch := omega) only [«core:deflate/core:deflate/Output::allow», «core:deflate/SYMBOL_ROOM», hl, i32_lit,
    i32_sub, i32_add, pure_bind, hmin, allowed]
  rfl

/-- A stream paused within `mx` is paused within any bound it has not passed. -/
theorem Paused.allow {data : ByteArray} {c Q : Nat} {o : Output} {base s mx w : Nat} {pre : ByteArray}
    {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32} {out : ByteArray} {z : IS} {mem : Mem}
    (h : Paused data c Q o base s mx w pre E run0 X t out z mem) (M : Int32) (mx' : Nat) (hmx : s + out.size ≤ mx') :
    Paused data c Q { o with max := M } base s mx' w pre E run0 X t out
      { z with output := { z.output with max := M } } mem := by
  obtain ⟨a, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, -, h11, h12⟩ := h
  exact ⟨a, bytes, h1, h2, h3, h4, h5, h6, by rw [h7]; rfl, h8, h9, hmx, h11, h12⟩

end TranslatedInflateUpdate
