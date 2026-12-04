import Translated.Zlib
import Zlib.Checksum
import Wado.Lemmas

/-!
# `core:zlib`'s `adler32`, as `wado lean` translates it, equals `Zlib.adler32`

`adler32_eq` holds on every input a `ListView<u8>` can hold. The
translation loads 16 bytes at a time into a `v128` and keeps, per 32-bit lane,
the running byte sums (`S`), the sums of those before each block (`Pre`) and
the bytes weighted by their distance to the block's end (`W`). Once per 2048
blocks it folds the lanes into both sums and reduces them. `go_blocks` proves
the fold equals taking the bytes one at a time, and `lanes_lt` that no lane
wraps.
-/

open Wado Translated

namespace TranslatedAdler32

/-! ## Folds over a byte range -/

/-- `n` steps of `f` over `data` from index `q`. -/
def go {β} (f : β → UInt8 → β) (data : ByteArray) : Nat → Nat → β → β
  | 0, _, s => s
  | n + 1, q, s => go f data n (q + 1) (f s data[q]!)

theorem go_add {β} (f : β → UInt8 → β) (data : ByteArray) (m n q s) :
    go f data (m + n) q s = go f data n (q + m) (go f data m q s) := by
  induction m generalizing q s with
  | zero => simp only [Nat.zero_add, Nat.add_zero, go]
  | succ m ih => rw [Nat.add_right_comm, go, ih, go, Nat.add_assoc, Nat.add_comm 1 m]

theorem go_succ {β} (f : β → UInt8 → β) (data : ByteArray) (n q s) :
    go f data (n + 1) q s = f (go f data n q s) data[q + n]! := by
  rw [go_add]; rfl

theorem foldl_go {β} (data : ByteArray) (f : β → UInt8 → β) (s : β) :
    data.foldl f s = go f data data.size 0 s := by
  suffices ∀ i j s, j + i = data.size →
      ByteArray.foldlM.loop (m := Id) (fun b a => pure (f b a)) data data.size (Nat.le_refl _) i j s
        = go f data i j s by
    simp only [ByteArray.foldl, ByteArray.foldlM, Nat.le_refl, ↓reduceDIte, Nat.sub_zero, Id.run]
    exact this _ _ _ (Nat.zero_add _)
  intro i
  induction i with
  | zero => intro j s _; rw [ByteArray.foldlM.loop]; split <;> rfl
  | succ i ih =>
    intro j s hij
    rw [ByteArray.foldlM.loop, dite_eq_left_of_eq_true (eq_true (by omega)), go]
    simp only [bind]
    rw [ih (j + 1) _ (by omega), getElem!_pos data j (by omega)]
    rfl

/-- A byte of Adler-32 as `Zlib.adler32` takes it. -/
def modStep (s : Nat × Nat) (b : UInt8) : Nat × Nat :=
  ((s.1 + b.toNat) % 65521, (s.2 + (s.1 + b.toNat) % 65521) % 65521)

/-- A byte of Adler-32 as the translation takes it, unreduced. -/
def rawStep (s : Nat × Nat) (b : UInt8) : Nat × Nat := (s.1 + b.toNat, s.2 + (s.1 + b.toNat))

theorem go_mod (data : ByteArray) (n q a b : Nat) :
    go modStep data n q (a % 65521, b % 65521)
      = ((go rawStep data n q (a, b)).1 % 65521, (go rawStep data n q (a, b)).2 % 65521) := by
  induction n generalizing q a b with
  | zero => rfl
  | succ n ih =>
    rw [go, go, ← ih]
    simp only [modStep, rawStep, Nat.mod_add_mod, Nat.add_mod_mod]

theorem go_mod_lt (data : ByteArray) (n q a b : Nat) (ha : a < 65521) (hb : b < 65521) :
    (go modStep data n q (a, b)).1 < 65521 ∧ (go modStep data n q (a, b)).2 < 65521 := by
  induction n generalizing q a b with
  | zero => exact ⟨ha, hb⟩
  | succ n ih => exact ih _ _ _ (Nat.mod_lt _ (by decide)) (Nat.mod_lt _ (by decide))

theorem go_raw_bound (data : ByteArray) (n q a b : Nat) :
    (go rawStep data n q (a, b)).1 ≤ a + 255 * n ∧
      2 * (go rawStep data n q (a, b)).2 ≤ 2 * b + 2 * n * a + 255 * n * (n + 1) := by
  induction n with
  | zero => simp [go]
  | succ n ih =>
    rw [go_succ]
    have hx := (data[q + n]!).toNat_lt
    simp only [rawStep]
    simp only [Nat.mul_add, Nat.add_mul, Nat.mul_one] at *
    omega

/-- The sums after `c` bytes from `q`, starting from `(a, b)`. -/
def G (bytes : ByteArray) (a b q c : Nat) : Nat × Nat := go modStep bytes c q (a, b)

theorem spec_eq_G (bytes : ByteArray) :
    Zlib.adler32 bytes
      = UInt32.ofNat ((G bytes 1 0 0 bytes.size).2 * 65536 + (G bytes 1 0 0 bytes.size).1) := by
  have : (fun (s : Nat × Nat) (b : UInt8) =>
      match s with
      | (s1, s2) =>
        ((s1 + b.toNat) % Zlib.adlerBase, (s2 + (s1 + b.toNat) % Zlib.adlerBase) % Zlib.adlerBase))
      = modStep := by
    funext s b; rfl
  simp only [Zlib.adler32, this, foldl_go, G]

/-! ## The translated functions `adler32` calls -/

theorem i32_min (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) :
    «core:prelude/numeric.wado/i32::min» (Int32.ofNat a) (Int32.ofNat b)
      = pure (Int32.ofNat (min a b)) := by
  simp only [«core:prelude/numeric.wado/i32::min», Builtin.select, Int32.ofNat_lt_iff_lt ha hb]
  by_cases h : a < b
  · simp [h, Nat.min_eq_left (Nat.le_of_lt h)]
  · simp [h, Nat.min_eq_right (Nat.le_of_not_lt h)]

abbrev Iter := «core:prelude/range.wado/RangeExclusiveIter<i32>»

/-- The range iterator at `j` of `0..<n`. -/
def iter (j n : Nat) : Iter := { next := Int32.ofNat j, «end» := Int32.ofNat n }

theorem next_some (j n : Nat) (h : j < n) (hn : n < 2 ^ 31) :
    «core:prelude/range.wado/core:prelude/range.wado/RangeExclusiveIter<i32>^core:prelude/iter.wado/Iterator::next» (iter j n)
      = pure («core:prelude/option.wado/Option<i32>».Some (Int32.ofNat j), iter (j + 1) n) := by
  simp (disch := omega) only [«core:prelude/range.wado/core:prelude/range.wado/RangeExclusiveIter<i32>^core:prelude/iter.wado/Iterator::next»,
    «core:prelude/range.wado/i32^core:prelude/range.wado/Step::next_step», iter, GE.ge, i32_le, i32_lit,
    i32_beq, i32_add, show ¬ n ≤ j by omega, show j ≠ 2147483647 by omega, decide_false,
    Bool.false_eq_true, ↓reduceIte, pure_bind]

theorem next_none (n : Nat) (hn : n < 2 ^ 31) :
    «core:prelude/range.wado/core:prelude/range.wado/RangeExclusiveIter<i32>^core:prelude/iter.wado/Iterator::next» (iter n n)
      = pure («core:prelude/option.wado/Option<i32>».None, iter n n) := by
  simp (disch := omega) only [«core:prelude/range.wado/core:prelude/range.wado/RangeExclusiveIter<i32>^core:prelude/iter.wado/Iterator::next»,
    iter, GE.ge, i32_le, Nat.le_refl, decide_true, ↓reduceIte]

theorem lane_sum_lanes (x : Nat → Nat) (hx : ∀ i, x i < 2 ^ 31) :
    lane_sum (V128.ofLanes 32 fun i => (x i : Int)) = pure (UInt64.ofNat (x 0 + x 1 + x 2 + x 3)) := by
  simp (disch := first | decide | exact hx _) only [lane_sum, i32_lit, i32x4_extract_lanes, pure_bind,
    cast_i32_u64, u64_add]

theorem from_i16x8 (x0 x1 x2 x3 x4 x5 x6 x7 : Int32) :
    «core:simd/core:simd/i16x8^core:prelude/traits.wado/From<Array<i32>>::from» #[x0, x1, x2, x3, x4, x5, x6, x7]
      = pure (V128.ofLanes 16 fun i => ([x0, x1, x2, x3, x4, x5, x6, x7][i]?.getD 0).toInt) := by
  unfold «core:simd/core:simd/i16x8^core:prelude/traits.wado/From<Array<i32>>::from»
  unfold «core:simd/core:simd/lane<i32>»
  simp only [Builtin.array_len, List.size_toArray, List.length_cons, List.length_nil, Nat.reduceAdd, pure_bind]
  simp (disch := decide) only [i32_lit, i32_lt, Builtin.array_get_value, Nat.reduceLT, decide_true,
    ↓reduceIte, Int32.toInt_ofNat_of_lt, Int.toNat_natCast, List.getElem?_toArray,
    List.getElem?_cons_succ, List.getElem?_cons_zero, Slot.read, pure_bind, Builtin.i16x8_splat]
  simp (disch := decide) only [i16x8_replace_lane_lanes, pure_bind]
  congr 1

/-- The weights of the bytes in a block's first half. -/
theorem weights_low :
    «core:simd/core:simd/i16x8^core:prelude/traits.wado/From<Array<i32>>::from»
      #[(16 : Int32), (15 : Int32), (14 : Int32), (13 : Int32), (12 : Int32), (11 : Int32), (10 : Int32), (9 : Int32)]
      = pure (V128.ofLanes 16 fun i => ((16 - i : Nat) : Int)) := by
  rw [from_i16x8]
  congr 1

/-- The weights of the bytes in a block's second half. -/
theorem weights_high :
    «core:simd/core:simd/i16x8^core:prelude/traits.wado/From<Array<i32>>::from»
      #[(8 : Int32), (7 : Int32), (6 : Int32), (5 : Int32), (4 : Int32), (3 : Int32), (2 : Int32), (1 : Int32)]
      = pure (V128.ofLanes 16 fun i => ((8 - i : Nat) : Int)) := by
  rw [from_i16x8]
  congr 1

/-! ## The lanes after `j` blocks of 16 bytes -/

section
variable (data : ByteArray) (p : Nat)

/-- Byte `k` of block `j` from `p`. -/
def byte (j k : Nat) : Nat := data[p + 16 * j + k]!.toNat

/-- What a block of bytes `c` adds to lane `i` of `sums`: four bytes. -/
abbrev quad (c : Nat → Nat) (i : Nat) : Nat :=
  c (2 * (2 * i)) + c (2 * (2 * i) + 1) + (c (2 * (2 * i + 1)) + c (2 * (2 * i + 1) + 1))

/-- What a block of bytes `c` adds to lane `i` of `weighted`: four bytes, each times the
number of bytes of the block from it to the block's end. -/
abbrev wt (c : Nat → Nat) (i : Nat) : Nat :=
  c (2 * i) * (16 - 2 * i) + c (2 * i + 1) * (16 - (2 * i + 1))
    + (c (2 * i + 8) * (8 - 2 * i) + c (2 * i + 1 + 8) * (8 - (2 * i + 1)))

/-- Lane `i` of `sums` after `j` blocks. -/
def S : Nat → Nat → Nat
  | 0, _ => 0
  | j + 1, i => S j i + quad (byte data p j) i

/-- Lane `i` of `prefix_sums` after `j` blocks. -/
def Pre : Nat → Nat → Nat
  | 0, _ => 0
  | j + 1, i => Pre j i + S data p j i

/-- Lane `i` of `weighted` after `j` blocks. -/
def W : Nat → Nat → Nat
  | 0, _ => 0
  | j + 1, i => W j i + wt (byte data p j) i

theorem byte_lt (j k : Nat) : byte data p j k < 256 := (data[p + 16 * j + k]!).toNat_lt

theorem S_le (j i : Nat) : S data p j i ≤ 1020 * j := by
  induction j with
  | zero => simp [S]
  | succ j ih =>
    have h := byte_lt data p j
    simp only [S, quad]
    have := h (2 * (2 * i)); have := h (2 * (2 * i) + 1)
    have := h (2 * (2 * i + 1)); have := h (2 * (2 * i + 1) + 1)
    omega

theorem Pre_le (j i : Nat) : 2 * Pre data p j i + 1020 * j ≤ 1020 * (j * j) := by
  induction j with
  | zero => simp [Pre]
  | succ j ih =>
    have := S_le data p j i
    simp only [Pre, Nat.mul_add, Nat.add_mul, Nat.mul_one, Nat.one_mul] at *
    omega

theorem W_le (j i : Nat) : W data p j i ≤ 11730 * j := by
  induction j with
  | zero => simp [W]
  | succ j ih =>
    have h := byte_lt data p j
    have m : ∀ k w, byte data p j k * w ≤ 255 * w := fun k _ =>
      Nat.mul_le_mul_right _ (by have := h k; omega)
    have := m (2 * i) (16 - 2 * i); have := m (2 * i + 1) (16 - (2 * i + 1))
    have := m (2 * i + 8) (8 - 2 * i); have := m (2 * i + 1 + 8) (8 - (2 * i + 1))
    simp only [W, wt]
    omega

/-- Lanes after at most 2048 blocks hold below `2 ^ 31`, so none wraps and the
signed extract reads each as it is. -/
theorem lanes_lt (j i : Nat) (hj : j ≤ 2048) :
    S data p j i < 2 ^ 31 ∧ Pre data p j i < 2 ^ 31 ∧ W data p j i < 2 ^ 31 := by
  have := S_le data p j i
  have := Pre_le data p j i
  have := W_le data p j i
  have : j * j ≤ 2048 * j := Nat.mul_le_mul_right _ hj
  omega

end

/-- Sixteen bytes of Adler-32, unreduced. -/
theorem go_block (data : ByteArray) (r A B : Nat) :
    let c := fun k => data[r + k]!.toNat
    go rawStep data 16 r (A, B)
      = (A + (c 0 + c 1 + c 2 + c 3 + c 4 + c 5 + c 6 + c 7 + c 8 + c 9 + c 10 + c 11 + c 12 + c 13
            + c 14 + c 15),
        B + 16 * A + (16 * c 0 + 15 * c 1 + 14 * c 2 + 13 * c 3 + 12 * c 4 + 11 * c 5 + 10 * c 6
            + 9 * c 7 + 8 * c 8 + 7 * c 9 + 6 * c 10 + 5 * c 11 + 4 * c 12 + 3 * c 13 + 2 * c 14
            + c 15)) := by
  intro c
  simp only [go, rawStep, c, Nat.add_zero, Nat.add_assoc, Nat.reduceAdd]
  ext <;> simp only <;> omega

/-- `j` blocks of Adler-32, unreduced, from the lanes the loop keeps. -/
theorem go_blocks (data : ByteArray) (p j A B : Nat) :
    go rawStep data (16 * j) p (A, B)
      = (A + (S data p j 0 + S data p j 1 + S data p j 2 + S data p j 3),
        B + 16 * j * A + 16 * (Pre data p j 0 + Pre data p j 1 + Pre data p j 2 + Pre data p j 3)
          + (W data p j 0 + W data p j 1 + W data p j 2 + W data p j 3)) := by
  induction j with
  | zero => simp [go, S, Pre, W]
  | succ j ih =>
    rw [Nat.mul_succ, go_add, ih, go_block]
    simp only [S, Pre, W, quad, wt, byte, Nat.reduceMul, Nat.reduceAdd, Nat.reduceSub, Nat.mul_zero,
      Nat.add_zero, Nat.mul_one, Nat.mul_add, Nat.add_mul]
    ext <;> simp only <;> omega

/-! ## The loops' locals -/

section
variable (data : ByteArray)

/-- Bytes the outer loop has taken after `g` groups of at most 2048 blocks. -/
def taken (len g : Nat) : Nat := 16 * min (len / 16) (2048 * g)

/-- The outer loop's locals after `g` groups. -/
def Rout (a b q len g : Nat) : UInt64 × UInt64 × Int32 :=
  (UInt64.ofNat (G data a b q (taken len g)).1, UInt64.ofNat (G data a b q (taken len g)).2,
    Int32.ofNat (q + taken len g))

/-- The inner loop's locals after `j` of `nb` blocks from `p`. -/
def Rin (p nb j : Nat) : Int32 × V128 × V128 × V128 × Iter :=
  (Int32.ofNat (p + 16 * j), V128.ofLanes 32 (fun i => (S data p j i : Int)),
    V128.ofLanes 32 (fun i => (Pre data p j i : Int)), V128.ofLanes 32 (fun i => (W data p j i : Int)),
    iter j nb)

/-- The tail loop's locals after `j` bytes from `t`. -/
def Rtail (A B t j : Nat) : UInt64 × UInt64 × Int32 :=
  (UInt64.ofNat (go rawStep data j t (A, B)).1, UInt64.ofNat (go rawStep data j t (A, B)).2,
    Int32.ofNat (t + j))

end

theorem bytes_lanes (data : ByteArray) (p j : Nat) :
    (Bits.ofNat (digits 8 (fun k => data[p + 16 * j + k]!.toNat) (Bits.width V128)) : V128)
      = V128.ofLanes 8 fun k => (byte data p j k : Int) :=
  (ofLanes_digits 8 (byte data p j) (byte_lt data p j)).symm

/-! ## The proof -/

theorem unchecked_yields (data : ByteArray) (buf : «core:linear/ListView<u8>») (P a b q len F : Nat)
    (hp : buf.ptr = Int32.ofNat P) (ha : a < 65521) (hb : b < 65521) (hq : q + len < 2 ^ 31)
    (hF : len / 16 + 2049 ≤ F) :
    Yields F («adler32$unchecked» (UInt32.ofNat (b * 65536 + a)) buf (Int32.ofNat q) (Int32.ofNat len))
      (UInt32.ofNat ((G data a b q len).2 * 65536 + (G data a b q len).1))
      (Viewed P data q (q + len) buf.released) := by
  have live : ∀ mem, Viewed P data q (q + len) buf.released mem → mem.cells[buf.released.id]? = some 0 :=
    fun _ h => h.2
  simp only [«adler32$unchecked», weights_low, weights_high, pure_bind]
  simp (disch := omega) only [low_half, high_half, cast_u32_u64, i32_add, i32_lit, splat32_zero, pure_bind]
  refine Yields.bind (loop_yields _ _ (Rout data a b q len) ((len / 16 + 2047) / 2048) F
    (by simp [Rout, taken, G, go]) (by omega) ?_ ?_) ?_
  · intro g hg
    have hc : taken len g = 32768 * g := by simp only [taken]; omega
    have hc1 : taken len (g + 1) = 32768 * g + 16 * min ((len - 32768 * g) / 16) 2048 := by
      simp only [taken]; omega
    simp only [Rout, hc, hc1]
    generalize hk : min ((len - 32768 * g) / 16) 2048 = nb at *
    have hnb : 0 < nb ∧ nb ≤ 2048 ∧ 32768 * g + 16 * nb ≤ len := by omega
    simp (disch := omega) only [GE.ge, i32_sub, Nat.add_sub_add_left, i32_le, i32_shr4, ADLER_BLOCKS,
      pure_bind, i32_lit, i32_min, hk]
    simp only [show 16 ≤ len - 32768 * g by omega, decide_true, Bool.not_true, Bool.false_eq_true,
      ↓reduceIte, «core:prelude/range.wado/core:prelude/range.wado/RangeExclusive<i32>^core:prelude/iter.wado/IntoIterator::into_iter»,
      pure_bind]
    generalize hpq : q + 32768 * g = p at *
    have hpl : q ≤ p ∧ p + 16 * nb ≤ q + len := by omega
    refine Yields.bind (loop_yields _ _ (Rin data p nb) nb F rfl (by omega) ?_ ?_) ?_
    · intro j hj
      have hl := fun i => lanes_lt data p j i (by omega)
      have hc := byte_lt data p j
      have hm : ∀ k w, byte data p j k * w ≤ 255 * w := fun k _ =>
        Nat.mul_le_mul_right _ (by have := hc k; omega)
      have hS1 := fun i => S_le data p (j + 1) i
      have hW1 := fun i => W_le data p (j + 1) i
      simp only [S, W] at hS1 hW1
      simp (disch := omega) only [Rin, next_some, pure_bind,
        «core:linear/core:linear/ListView<u8>::load_at$unchecked<v128>», hp, bind_assoc]
      refine Yields.bind (shared_get_false _ live) ?_
      simp only [Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
      refine Yields.bind ((load_yields P (p + 16 * j) data q (q + len) F (by omega)
        (by show p + 16 * j + 16 ≤ q + len; omega) (by decide)).mono fun _ h => h.1) ?_
      simp only [bytes_lanes]
      rw [i32x4_add_lanes (Pre data p j) (S data p j) (fun i => by have := hl i; omega)
          (fun i => by have := hl i; omega),
        i16x8_extadd_pairwise_lanes (byte data p j) hc, i16x8_extend_low_lanes _ hc,
        i16x8_extend_high_lanes _ hc]
      simp only [pure_bind]
      rw [i32x4_extadd_pairwise_lanes (fun i => byte data p j (2 * i) + byte data p j (2 * i + 1))
          (fun i => by have := hc (2 * i); have := hc (2 * i + 1); omega),
        i32x4_dot_lanes (byte data p j) (fun i => 16 - i) (fun i => by have := hc i; omega)
          (fun i => by omega),
        i32x4_dot_lanes (fun i => byte data p j (i + 8)) (fun i => 8 - i)
          (fun i => by have := hc (i + 8); omega) (fun i => by omega)]
      simp only [pure_bind]
      rw [i32x4_add_lanes (S data p j) (quad (byte data p j)) (fun i => by have := hl i; omega)
          (fun i => by have := hS1 i; omega),
        i32x4_add_lanes
          (fun i => byte data p j (2 * i) * (16 - 2 * i) + byte data p j (2 * i + 1) * (16 - (2 * i + 1)))
          (fun i => byte data p j (2 * i + 8) * (8 - 2 * i) + byte data p j (2 * i + 1 + 8) * (8 - (2 * i + 1)))
          (fun i => by have := hm (2 * i) (16 - 2 * i); have := hm (2 * i + 1) (16 - (2 * i + 1)); omega)
          (fun i => by have := hm (2 * i + 8) (8 - 2 * i); have := hm (2 * i + 1 + 8) (8 - (2 * i + 1)); omega)]
      simp only [pure_bind]
      rw [i32x4_add_lanes (W data p j) (wt (byte data p j)) (fun i => by have := hl i; omega)
          (fun i => by have := hW1 i; omega)]
      simp only [pure_bind, i32_add]
      exact Yields.pure_of_eq (by rw [Nat.mul_succ, Nat.add_assoc]; rfl)
    · simp (disch := omega) only [Rin, next_none, pure_bind]
      exact Yields.pure _ _ _
    · have hl := fun i => lanes_lt data p nb i hnb.2.1
      have h0 := hl 0; have h1 := hl 1; have h2 := hl 2; have h3 := hl 3
      generalize hA : (G data a b q (32768 * g)).fst = A
      generalize hB : (G data a b q (32768 * g)).snd = B
      have hAB : A < 65521 ∧ B < 65521 := hA ▸ hB ▸ go_mod_lt data _ _ _ _ ha hb
      have hnA : 16 * nb * A ≤ 16 * 2048 * 65521 :=
        Nat.mul_le_mul (Nat.mul_le_mul_left _ hnb.2.1) (Nat.le_of_lt hAB.1)
      simp only [Rin]
      rw [lane_sum_lanes _ (fun i => (hl i).2.2), lane_sum_lanes _ (fun i => (hl i).2.1),
        lane_sum_lanes _ (fun i => (hl i).1)]
      simp (disch := omega) only [pure_bind, cast_i32_u64, u64_lit, u64_mul, u64_add, u64_rem]
      refine Yields.pure_of_eq ?_
      have hG : G data a b q (32768 * g + 16 * nb)
          = ((go rawStep data (16 * nb) p (A, B)).1 % 65521, (go rawStep data (16 * nb) p (A, B)).2 % 65521) := by
        have : go modStep data (32768 * g) q (a, b) = (A % 65521, B % 65521) := by
          rw [Nat.mod_eq_of_lt hAB.1, Nat.mod_eq_of_lt hAB.2, ← hA, ← hB]; rfl
        rw [G, go_add, hpq, this, go_mod]
      rw [hG, go_blocks, ← hpq]
      simp only [Nat.add_assoc]
  · have hend : taken len ((len / 16 + 2047) / 2048) = 16 * (len / 16) := by simp only [taken]; omega
    simp (disch := omega) only [Rout, hend, GE.ge, i32_sub, Nat.add_sub_add_left, i32_le,
      show ¬ 16 ≤ len - 16 * (len / 16) by omega, decide_false, Bool.not_false, ↓reduceIte]
    exact Yields.pure _ _ _
  · have hend : taken len ((len / 16 + 2047) / 2048) = 16 * (len / 16) := by simp only [taken]; omega
    simp only [Rout, hend]
    generalize hA : (G data a b q (16 * (len / 16))).fst = A
    generalize hB : (G data a b q (16 * (len / 16))).snd = B
    have hAB : A < 65521 ∧ B < 65521 := hA ▸ hB ▸ go_mod_lt data _ _ _ _ ha hb
    have ht : q + 16 * (len / 16) + len % 16 = q + len := by omega
    generalize hT : q + 16 * (len / 16) = t at *
    refine Yields.bind (loop_yields _ _ (Rtail data A B t) (len % 16) F (by simp [Rtail, go]) (by omega)
      ?_ ?_) ?_
    · intro j hj
      simp (disch := omega) only [Rtail, i32_lt, show t + j < q + len by omega, decide_true,
        Bool.not_true, Bool.false_eq_true, ↓reduceIte, «core:linear/core:linear/ListView<u8>::at$unchecked»,
        bind_assoc]
      refine Yields.bind (shared_get_false _ live) ?_
      simp only [Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte, hp, Builtin.size_of,
        show Bits.width UInt8 = 1 from rfl, i32_mul, Nat.mul_one, pure_bind]
      refine Yields.bind ((load_u8_yields P (t + j) data q (q + len) F (by omega) (by omega)).mono
        fun _ h => h.1) ?_
      simp only [cast_u8_u64, u64_add, i32_add]
      refine Yields.pure_of_eq ?_
      simp only [go_succ, rawStep, Nat.add_assoc]
    · simp (disch := omega) only [Rtail, i32_lt, ht, Nat.lt_irrefl, decide_false, Bool.not_false,
        ↓reduceIte]
      exact Yields.pure _ _ _
    · have h1 := go_raw_bound data (len % 16) t A B
      have h2 : 2 * (len % 16) * A ≤ 2 * 15 * 65521 :=
        Nat.mul_le_mul (Nat.mul_le_mul_left _ (by omega)) (by omega)
      have h3 : 255 * (len % 16) * (len % 16 + 1) ≤ 255 * 15 * 16 :=
        Nat.mul_le_mul (Nat.mul_le_mul_left _ (by omega)) (by omega)
      simp (disch := omega) only [Rtail, show (65521 : UInt64) = UInt64.ofNat 65521 from rfl, u64_rem,
        pure_bind]
      rw [halves64 _ _ (by omega) (by omega), cast_u64_u32]
      refine Yields.pure_of_eq ?_
      have hG : G data a b q len
          = ((go rawStep data (len % 16) t (A, B)).1 % 65521, (go rawStep data (len % 16) t (A, B)).2 % 65521) := by
        have : go modStep data (16 * (len / 16)) q (a, b) = (A % 65521, B % 65521) := by
          rw [Nat.mod_eq_of_lt hAB.1, Nat.mod_eq_of_lt hAB.2, ← hA, ← hB]; rfl
        have e : go modStep data len q (a, b)
            = go modStep data (len % 16) t (go modStep data (16 * (len / 16)) q (a, b)) := by
          rw [← hT, ← go_add, Nat.div_add_mod]
        rw [G, e, this, go_mod]
      rw [hG]

theorem checked_yields (data : ByteArray) (buf : «core:linear/ListView<u8>») (P a b q len N F : Nat)
    (hp : buf.ptr = Int32.ofNat P) (hl : buf.len = Int32.ofNat N) (hN : N < 2 ^ 31)
    (hqn : q + len ≤ N) (ha : a < 65521) (hb : b < 65521) (hF : len / 16 + 2049 ≤ F) :
    Yields F (adler32 (UInt32.ofNat (b * 65536 + a)) buf (Int32.ofNat q) (Int32.ofNat len))
      (UInt32.ofNat ((G data a b q len).2 * 65536 + (G data a b q len).1))
      (Viewed P data q (q + len) buf.released) := by
  simp (disch := omega) only [adler32, hl, i32_lit, i32_le, i32_sub, Nat.zero_le, decide_true,
    Bool.true_and, show len ≤ N - q by omega, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  exact unchecked_yields data buf P a b q len F hp ha hb (by omega) hF

/-- The translated `adler32` over every byte array a `ListView<u8>` can hold,
from any memory that holds it at the view's address and in which the view is
live, is `Zlib.adler32`'s, and leaves memory as it found it. -/
theorem adler32_eq (data : ByteArray) (buf : «core:linear/ListView<u8>») (P F : Nat)
    (hp : buf.ptr = Int32.ofNat P) (hl : buf.len = Int32.ofNat data.size)
    (hs : data.size < 2 ^ 31) (hF : data.size / 16 + 2049 ≤ F) (mem : Mem)
    (hm : Viewed P data 0 data.size buf.released mem) :
    adler32 1 buf 0 (Int32.ofNat data.size) mem F = .ok (Zlib.adler32 data, mem) := by
  rw [spec_eq_G]
  exact checked_yields data buf P 1 0 0 data.size data.size F hp hl hs (by omega) (by decide)
    (by decide) hF mem (by rw [Nat.zero_add]; exact hm)

/-- info: 'TranslatedAdler32.adler32_eq' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms adler32_eq

/-- info: 'TranslatedAdler32.checked_yields' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms checked_yields

/-- info: 'TranslatedAdler32.go_blocks' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms go_blocks

/-- info: 'TranslatedAdler32.lanes_lt' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms lanes_lt

end TranslatedAdler32
