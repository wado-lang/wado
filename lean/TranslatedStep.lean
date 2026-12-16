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
theorem i32_max (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    «core:prelude/numeric.wado/i32::max» (Int32.ofNat a) (Int32.ofNat b) = pure (Int32.ofNat (max a b)) := by
  simp only [«core:prelude/numeric.wado/i32::max», Builtin.select, gt_iff_lt, i32_lt b a hb ha]
  by_cases h : b < a
  · simp only [h, decide_true, ↓reduceIte, Nat.max_eq_left (Nat.le_of_lt h)]
  · simp only [h, decide_false, Bool.false_eq_true, ↓reduceIte, Nat.max_eq_right (Nat.le_of_not_lt h)]

/-- The capacity `grown_capacity` returns: double the block, or what is needed,
capped at `i32::MAX`. -/
def grownSize (B need : Nat) : Nat := if 1073741823 < B then 2147483647 else max (B * 2) need

theorem grownSize_bounds (B need : Nat) (hB : B < 2 ^ 31) (hn : need < 2 ^ 31) :
    need ≤ grownSize B need ∧ grownSize B need < 2 ^ 31 := by
  simp only [grownSize]; split <;> omega

/-- Below the cap, `grownSize` is `List`'s doubling, so a proof about a list
that stays short reads it as `max`. -/
@[wado_step]
theorem grownSize_doubles (B need : Nat) (hB : B ≤ 1073741823) : grownSize B need = max (B * 2) need := by
  simp only [grownSize, show ¬1073741823 < B by omega, ↓reduceIte]

@[wado_step]
theorem i64_clamp (v lo hi : Nat) (hv : v < 2 ^ 63) (hlo : lo < 2 ^ 63) (hhi : hi < 2 ^ 63) (h : lo ≤ hi) :
    «core:prelude/numeric.wado/i64::clamp» (Int64.ofNat v) (Int64.ofNat lo) (Int64.ofNat hi) =
      pure (Int64.ofNat (min (max v lo) hi)) := by
  simp only [«core:prelude/numeric.wado/i64::clamp», «core:prelude/numeric.wado/i64::clamp$unchecked»,
    «core:prelude/numeric.wado/i64::max», «core:prelude/numeric.wado/i64::min», Builtin.select, gt_iff_lt,
    i64_le lo hi hlo hhi, h, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte, i64_lt lo v hlo hv,
    pure_bind, decide_eq_true_eq]
  by_cases h1 : lo < v
  · simp only [h1, ↓reduceIte, i64_lt v hi hv hhi, Nat.max_eq_left (Nat.le_of_lt h1)]
    by_cases h2 : v < hi
    · simp only [h2, ↓reduceIte, Nat.min_eq_left (Nat.le_of_lt h2)]
    · simp only [h2, ↓reduceIte, Nat.min_eq_right (Nat.le_of_not_lt h2)]
  · simp only [h1, ↓reduceIte, i64_lt lo hi hlo hhi, Nat.max_eq_right (Nat.le_of_not_lt h1)]
    by_cases h2 : lo < hi
    · simp only [h2, ↓reduceIte, Nat.min_eq_left (Nat.le_of_lt h2)]
    · simp only [h2, ↓reduceIte, Nat.min_eq_right (Nat.le_of_not_lt h2)]

@[wado_step]
theorem grown_capacity (B need : Nat) (hB : B < 2 ^ 31) (hn : need < 2 ^ 31) :
    «core:prelude/array.wado/grown_capacity» (Int32.ofNat B) (Int32.ofNat need) = pure (Int32.ofNat (grownSize B need)) := by
  have hm : min (max (B * 2) need) 2147483647 = grownSize B need := by simp only [grownSize]; split <;> omega
  simp only [«core:prelude/array.wado/grown_capacity», i32_lit, i64_lit, cast_i32_i64 B hB, cast_i32_i64 need hn,
    cast_i32_i64 2147483647 (by omega), i64_mul,
    i64_clamp (B * 2) need 2147483647 (by omega) (by omega) (by omega) (by omega), pure_bind, hm]
  rw [cast_i64_i32 (grownSize B need) (grownSize_bounds B need hB hn).2]

@[wado_step]
theorem array_new_ok {α : Type} [Inhabited α] (n : Nat) (hn : n < 2 ^ 31) :
    Builtin.array_new (α := α) (Int32.ofNat n) = pure (Array.replicate n default) := by
  simp only [Builtin.array_new, i32_lit, i32_lt n 0 hn (by omega), Nat.not_lt_zero, ↓reduceIte,
    Int32.toInt_ofNat_of_lt hn, Int.toNat_natCast]

@[wado_step]
theorem array_set_ok {α : Type} (a : Array α) (k : Nat) (v : α) (hk : k < a.size) (hk31 : k < 2 ^ 31) :
    Builtin.array_set a (Int32.ofNat k) v = pure (a.set! k v) := by
  have h0 : (0 : Int32) ≤ Int32.ofNat k := by
    rw [Int32.le_iff_toInt_le, Int32.toInt_ofNat_of_lt hk31]; simp
  simp only [Builtin.array_set, Int32.toInt_ofNat_of_lt hk31, Int.toNat_natCast, h0, hk, and_self, ↓reduceIte]
  rfl

/-- What `array_copy` leaves in `dst`. -/
def copied {α : Type} (dst : Array α) (d : Nat) (src : Array α) (s n : Nat) : Array α :=
  (List.range n).foldl (fun acc k => (src[s + k]?).elim acc (acc.set! (d + k))) dst

@[simp, wado_step]
theorem copied_size {α : Type} (dst : Array α) (d : Nat) (src : Array α) (s n : Nat) :
    (copied dst d src s n).size = dst.size := by
  unfold copied
  generalize List.range n = l
  induction l generalizing dst with
  | nil => rfl
  | cons x l ih => cases h : src[s + x]? <;> simp_all [Option.elim]

@[wado_step]
theorem array_copy_ok {α : Type} (dst : Array α) (d : Nat) (src : Array α) (s n : Nat) (hd : d + n ≤ dst.size)
    (hs : s + n ≤ src.size) (hd31 : d + n < 2 ^ 31) (hs31 : s + n < 2 ^ 31) :
    Builtin.array_copy dst (Int32.ofNat d) src (Int32.ofNat s) (Int32.ofNat n) = pure (copied dst d src s n) := by
  simp only [Builtin.array_copy, Builtin.inside_ofNat _ _ _ hd hd31, Builtin.inside_ofNat _ _ _ hs hs31,
    Bool.and_self, ↓reduceIte, Int32.toInt_ofNat_of_lt (show d < 2 ^ 31 by omega),
    Int32.toInt_ofNat_of_lt (show s < 2 ^ 31 by omega), Int32.toInt_ofNat_of_lt (show n < 2 ^ 31 by omega),
    Int.toNat_natCast, copied]

theorem copied_get {α : Type} [Inhabited α] (dst : Array α) (d : Nat) (src : Array α) (s n t : Nat) (ht : t < dst.size) :
    (copied dst d src s n)[t]! =
      if d ≤ t ∧ t < d + n ∧ s + (t - d) < src.size then src[s + (t - d)]! else dst[t]! := by
  induction n with
  | zero => simp only [copied, List.range_zero, List.foldl_nil]; split <;> first | omega | rfl
  | succ n ih =>
    have hsz := copied_size dst d src s n
    simp only [copied, List.range_succ, List.foldl_append, List.foldl_cons, List.foldl_nil] at ih hsz ⊢
    generalize List.foldl _ dst (List.range n) = acc at ih hsz ⊢
    by_cases hs : s + n < src.size
    · rw [getElem?_pos src (s + n) hs]
      simp only [Option.elim, Array.set!_eq_setIfInBounds]
      rw [getElem!_pos _ t (by simp; omega), Array.getElem_setIfInBounds (by omega)]
      rw [getElem!_pos acc t (by omega)] at ih
      split
      · subst_vars
        have h1 : d ≤ d + n := by omega
        have h2 : d + n < d + (n + 1) := by omega
        rw [show s + (d + n - d) = s + n by omega, getElem!_pos src (s + n) hs]
        simp only [h1, h2, hs, and_self, ↓reduceIte]
      · rw [ih]; split <;> split <;> first | rfl | omega
    · rw [getElem?_neg src (s + n) hs]
      simp only [Option.elim]
      rw [ih]; split <;> split <;> first | rfl | omega

/-- The copy `to_array` makes of `n` elements of `src` from `s`. -/
theorem copied_fresh_get {α : Type} [Inhabited α] (src : Array α) (s n t : Nat) (ht : t < n) (hs : s + n ≤ src.size) :
    (copied (Array.replicate n default) 0 src s n)[t]! = src[s + t]! := by
  rw [copied_get _ _ _ _ _ _ (by simpa using ht)]
  simp only [Nat.sub_zero, Nat.zero_le, Nat.zero_add, ht, show s + t < src.size by omega, and_self, ↓reduceIte]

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

/-- info: 'TranslatedStep.grown_capacity' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms grown_capacity

/-- info: 'TranslatedStep.i64_clamp' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms i64_clamp

/-- info: 'TranslatedStep.grownSize_doubles' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms grownSize_doubles

end TranslatedStep

namespace TranslatedStep

@[wado_step]
theorem slice_slice (r : Array UInt8) (a b p e : Nat) (hp : p ≤ e) (he : e ≤ b - a) (hab : a ≤ b) (h31 : b < 2 ^ 31) :
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::slice»
      ({ repr := r, start := Int32.ofNat a, «end» := Int32.ofNat b } : Slice8) (Int32.ofNat p) (Int32.ofNat e) =
      pure { repr := r, start := Int32.ofNat (a + p), «end» := Int32.ofNat (a + e) } := by
  wado_step [«core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::slice»,
    «core:prelude/numeric.wado/i32::clamp», «core:prelude/numeric.wado/i32::clamp$unchecked»]

/-- The range `[a, b)` of a list, as a slice over its array. -/
theorem range_slice (input : «core:prelude/list.wado/List<u8>») (n a b : Nat) (hu : input.used = Int32.ofNat n)
    (hab : a ≤ b) (hb : b ≤ n) (hn : n < 2 ^ 31) :
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<core:prelude/range.wado/RangeExclusive<i32>>::index_value»
      input { start := Int32.ofNat a, «end» := Int32.ofNat b } = pure ⟨input.repr, Int32.ofNat a, Int32.ofNat b⟩ := by
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<core:prelude/range.wado/RangeExclusive<i32>>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/slice.wado/AsSlice::slice»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/slice.wado/AsSlice::as_slice»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_new», hu, pure_bind, i32_lit]
  rw [slice_slice _ 0 n a b hab (by omega) (by omega) hn]
  simp

end TranslatedStep
