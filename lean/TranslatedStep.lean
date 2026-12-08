import Translated.Deflate
import Wado.Step

/-!
# `wado_step` rewrites for the translated standard library

Each lemma turns a call on values in range into `pure` of its result, so
`wado_step` runs through it without unfolding it.
-/

open Wado Translated

namespace TranslatedStep

abbrev Slice8 := «core:prelude/slice.wado/Slice<u8>»

@[wado_step]
theorem i32_min (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    «core:prelude/numeric.wado/i32::min» (Int32.ofNat a) (Int32.ofNat b) = pure (Int32.ofNat (min a b)) := by
  simp only [«core:prelude/numeric.wado/i32::min», Builtin.select, i32_lt a b ha hb]
  by_cases h : a < b
  · simp only [h, decide_true, ↓reduceIte, Nat.min_eq_left (Nat.le_of_lt h)]
  · simp only [h, decide_false, Bool.false_eq_true, ↓reduceIte, Nat.min_eq_right (Nat.le_of_not_lt h)]

@[wado_step]
theorem get_u8 (arr : Array UInt8) (k : Nat) (hk : k < arr.size) (hk31 : k < 2 ^ 31) :
    Builtin.array_get_value (α := UInt8) arr (Int32.ofNat k) = pure arr[k]! := by
  simp (disch := omega) only [Builtin.array_get_value, Int32.toInt_ofNat_of_lt, Int.toNat_natCast,
    getElem?_pos arr k hk, getElem!_pos arr k hk, i32_lit, i32_lt, Nat.not_lt_zero, ↓reduceIte]
  rfl

@[wado_step]
theorem slice_len (r : Array UInt8) (a b : Nat) (_hab : a ≤ b) (_hb : b < 2 ^ 31) :
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len»
      ({ repr := r, start := Int32.ofNat a, «end» := Int32.ofNat b } : Slice8) = pure (Int32.ofNat (b - a)) := by
  simp (disch := omega) only [«core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len», i32_sub]

/-- An unchecked read, which only the array's own bounds stop. -/
@[wado_step]
theorem slice_at_unchecked (r : Array UInt8) (a b k : Nat) (hk : a + k < r.size) (hk31 : a + k < 2 ^ 31) :
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»
      ({ repr := r, start := Int32.ofNat a, «end» := Int32.ofNat b } : Slice8) (Int32.ofNat k) = pure r[a + k]! := by
  wado_step [«core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    get_u8]

@[wado_step]
theorem slice_at (r : Array UInt8) (a b k : Nat) (hk : k < b - a) (hb : b ≤ r.size) (hb31 : b < 2 ^ 31) :
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      ({ repr := r, start := Int32.ofNat a, «end» := Int32.ofNat b } : Slice8) (Int32.ofNat k) = pure r[a + k]! := by
  wado_step [«core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    slice_len, slice_at_unchecked]

attribute [wado_step] «core:zlib/GZIP_MAGIC1» «core:zlib/GZIP_MAGIC2» «core:zlib/GZIP_FRESERVED» «core:zlib/GZIP_FTEXT»
  «core:zlib/GZIP_FHCRC» «core:zlib/GZIP_FEXTRA» «core:zlib/GZIP_FNAME» «core:zlib/GZIP_FCOMMENT»

end TranslatedStep
