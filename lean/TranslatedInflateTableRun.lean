import TranslatedInflateTable

/-!
# `inflate_table`'s main loop, as `wado lean` translates it, runs the model

Each pass of the translated loop takes its locals and the table in linear
memory as `TranslatedInflateTable.step` takes the model's.
-/

open Wado Translated TranslatedInflateTable

namespace TranslatedInflateTableRun

abbrev L16 := «core:prelude/list.wado/List<u16>»

/-! ## Lists of `u16` -/

theorem get_yields (r : Array UInt16) (n : Nat) (hr : r.size = n) (hn : n < 2 ^ 31) (i F : Nat)
    (hi : i < n) (H : Mem → Prop) :
    Yields F
      («core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value»
        { repr := r, used := Int32.ofNat n } (Int32.ofNat i))
      r[i]! H := by
  simp (disch := omega) only [
    «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u16>::len», i32_lit, i32_lt, i32_le,
    Nat.zero_le, hi, decide_true, Bool.and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    pure_bind, Builtin.array_get_value, Int32.toInt_ofNat_of_lt, Int.toNat_natCast,
    Nat.not_lt_zero, getElem?_pos r i (by omega), getElem!_pos r i (by omega)]
  exact Yields.pure _ _ _

theorem set_yields (r : Array UInt16) (n : Nat) (hr : r.size = n) (hn : n < 2 ^ 31) (i F : Nat)
    (hi : i < n) (v : UInt16) (H : Mem → Prop) :
    Yields F
      («core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
        { repr := r, used := Int32.ofNat n } (Int32.ofNat i) v)
      ((), ({ repr := r.set! i v, used := Int32.ofNat n } : L16)) H := by
  simp (disch := omega) only [«core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
    «core:prelude/array.wado/Array<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
    i32_lit, i32_lt, i32_le, Nat.zero_le, hi, decide_true, Bool.and_true, Builtin.array_set,
    Int32.toInt_ofNat_of_lt, Int.toNat_natCast, hr, and_true, Bool.not_true,
    Bool.false_eq_true, ↓reduceIte, pure_bind, show ∀ x : UInt16, Slot.write x = x from fun _ => rfl]
  exact Yields.pure _ _ _

/-! ## Entries -/

theorem i32_shl (n k : Nat) (hk : k < 32) :
    Int32.ofNat n <<< Int32.ofNat k = Int32.ofNat (n * 2 ^ k) := by
  apply Int32.toBitVec_inj.mp
  have hs : (Int32.ofNat k).toBitVec.smod 32 = BitVec.ofNat 32 k := by
    revert k; decide
  rw [Int32.toBitVec_shiftLeft, hs,
    show (Int32.ofNat n).toBitVec = BitVec.ofNat 32 n from rfl,
    show (Int32.ofNat (n * 2 ^ k)).toBitVec = BitVec.ofNat 32 (n * 2 ^ k) from rfl]
  apply BitVec.eq_of_toNat_eq
  rw [BitVec.shiftLeft_eq', BitVec.toNat_shiftLeft, BitVec.toNat_ofNat, BitVec.toNat_ofNat,
    Nat.shiftLeft_eq, Nat.mod_eq_of_lt (show k < 2 ^ 32 by omega), Nat.mod_mul_mod, BitVec.toNat_ofNat]

theorem i32_or_add (a b j : Nat) (ha : a < 2 ^ j) :
    Int32.ofNat a ||| Int32.ofNat (b * 2 ^ j) = Int32.ofNat (a + b * 2 ^ j) := by
  apply Int32.toBitVec_inj.mp
  rw [Int32.toBitVec_or,
    show (Int32.ofNat a).toBitVec = BitVec.ofNat 32 a from rfl,
    show (Int32.ofNat (b * 2 ^ j)).toBitVec = BitVec.ofNat 32 (b * 2 ^ j) from rfl,
    show (Int32.ofNat (a + b * 2 ^ j)).toBitVec = BitVec.ofNat 32 (a + b * 2 ^ j) from rfl,
    ← BitVec.ofNat_or]
  · congr 1
    rw [Nat.mul_comm, Nat.add_comm, Nat.two_pow_add_eq_or_of_lt ha, Nat.or_comm]

theorem code_pack_yields (op bits val F : Nat) (ho : op < 256) (hb : bits < 256) (hv : val < 32768)
    (H : Mem → Prop) :
    Yields F («core:zlib/code_pack» (Int32.ofNat op) (Int32.ofNat bits) (Int32.ofNat val))
      (Int32.ofNat (pack op bits val)) H := by
  apply Yields.pure_of_eq
  rw [show (255 : Int32) = Int32.ofNat (2 ^ 8 - 1) from rfl, show (65535 : Int32) = Int32.ofNat (2 ^ 16 - 1) from rfl,
    show (8 : Int32) = Int32.ofNat 8 from rfl, show (16 : Int32) = Int32.ofNat 16 from rfl,
    i32_and_low _ _ (by decide), i32_and_low _ _ (by decide), i32_and_low _ _ (by decide),
    Nat.mod_eq_of_lt ho, Nat.mod_eq_of_lt hb, Nat.mod_eq_of_lt (show val < 2 ^ 16 by omega),
    i32_shl _ _ (by decide), i32_shl _ _ (by decide), i32_or_add _ _ _ (show op < 2 ^ 8 by omega),
    i32_or_add _ _ _ (show op + bits * 2 ^ 8 < 2 ^ 16 by omega)]
  rfl

/-! ## The backwards increment's loop -/

/-- Where the loop that finds `huff`'s highest clear bit below `k` stops: one
past that bit, or 0 where every bit is set. -/
def scan (h : Nat) : Nat → Nat
  | 0 => 0
  | k + 1 => if h / 2 ^ k % 2 = 0 then k + 1 else scan h k

theorem scan_le (h : Nat) : ∀ k, scan h k ≤ k
  | 0 => Nat.le_refl 0
  | k + 1 => by
    simp only [scan]; split
    · exact Nat.le_refl _
    · exact Nat.le_succ_of_le (scan_le h k)

theorem bit_mod (h n k : Nat) (hk : k < n) : h % 2 ^ n / 2 ^ k % 2 = h / 2 ^ k % 2 := by
  rw [show 2 ^ n = 2 ^ k * 2 ^ (n - k) by rw [← Nat.pow_add]; congr 1; omega, Nat.mod_mul,
    Nat.add_mul_div_left _ _ (Nat.two_pow_pos k), Nat.div_eq_of_lt (Nat.mod_lt _ (Nat.two_pow_pos k)),
    Nat.zero_add, Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow_iff_le_right'.mpr (by omega) : 2 ^ 1 ∣ 2 ^ (n - k))]

theorem scan_mod (h n : Nat) : ∀ k, k ≤ n → scan (h % 2 ^ n) k = scan h k
  | 0, _ => rfl
  | k + 1, hk => by simp only [scan, bit_mod h n k (by omega), scan_mod h n k (by omega)]

theorem bincr_scan : ∀ k h, bincr h k = if scan h k = 0 then 0 else h % 2 ^ (scan h k - 1) + 2 ^ (scan h k - 1)
  | 0, _ => rfl
  | k + 1, h => by
    simp only [bincr, scan]
    split
    · simp
    · rw [bincr_scan k, scan_mod h k k (Nat.le_refl k)]
      split
      · rfl
      · rw [Nat.mod_mod_of_dvd _ (Nat.pow_dvd_pow 2 (by have := scan_le h k; omega))]

theorem and_two_pow (h j : Nat) : h &&& 2 ^ j = h / 2 ^ j % 2 * 2 ^ j := by
  apply Nat.eq_of_testBit_eq; intro i
  rw [Nat.testBit_and, Nat.testBit_two_pow]
  by_cases hij : j = i
  · subst hij
    rcases Nat.mod_two_eq_zero_or_one (h / 2 ^ j) with e | e <;>
      simp [e, Nat.testBit_eq_decide_div_mod_eq, Nat.div_self (Nat.two_pow_pos j)]
  · rcases Nat.mod_two_eq_zero_or_one (h / 2 ^ j) with e | e <;>
      simp [e, hij]

theorem u32_bit (h j : Nat) (hh : h < 2 ^ 32) (hj : j < 32) :
    (UInt32.ofNat h &&& UInt32.ofNat (2 ^ j) != 0) = decide (h / 2 ^ j % 2 = 1) := by
  have h2 : 2 ^ j < 2 ^ 32 := Nat.pow_lt_pow_right (by decide) hj
  have : (UInt32.ofNat h &&& UInt32.ofNat (2 ^ j)).toNat = h / 2 ^ j % 2 * 2 ^ j := by
    rw [UInt32.toNat_and, UInt32.toNat_ofNat', UInt32.toNat_ofNat', Nat.mod_eq_of_lt hh,
      Nat.mod_eq_of_lt h2, and_two_pow]
  have hp := Nat.two_pow_pos j
  rcases Nat.mod_two_eq_zero_or_one (h / 2 ^ j) with e | e
  · have : UInt32.ofNat h &&& UInt32.ofNat (2 ^ j) = 0 := UInt32.toNat_inj.mp (by rw [this, e, Nat.zero_mul]; rfl)
    simp [this, e]
  · have : UInt32.ofNat h &&& UInt32.ofNat (2 ^ j) ≠ 0 := fun z => by
      rw [z, e] at this; simp at this; omega
    simp [this, e]

/-- One pass of the loop that finds `huff`'s highest clear bit, with `incr` at
`2 ^ (k - 1)`, or 0 where `k` is 0. -/
theorem incr_body_yields (h k F : Nat) (H : Mem → Prop) (hh : h < 2 ^ 32) (hk : k ≤ 32) :
    Yields F (do
        let mut incr := UInt32.ofNat (2 ^ k / 2)
        if (!((UInt32.ofNat h &&& incr) != (0 : UInt32))) then
          return Step.done 0 (incr)
        incr := (incr >>> (1 : UInt32))
        return .next (incr))
      (if k ≠ 0 ∧ h / 2 ^ (k - 1) % 2 = 1 then .next (UInt32.ofNat (2 ^ (k - 1) / 2))
       else .done 0 (UInt32.ofNat (2 ^ k / 2))) H := by
  cases k with
  | zero =>
    simp only [Nat.pow_zero, show 1 / 2 = 0 from rfl, ne_eq, not_true_eq_false, false_and, ↓reduceIte]
    rw [show UInt32.ofNat 0 = 0 from rfl, UInt32.and_zero]
    exact Yields.pure _ _ _
  | succ j =>
    simp only [Nat.pow_succ, Nat.mul_div_cancel _ (by decide : 0 < 2), u32_bit h j hh (by omega),
      Nat.add_sub_cancel, ne_eq, Nat.add_one_ne_zero, not_false_eq_true, true_and]
    by_cases e : h / 2 ^ j % 2 = 1
    · simp only [e, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
        show (1 : UInt32) = UInt32.ofNat 1 from rfl,
        u32_shr (2 ^ j) 1 (Nat.pow_lt_pow_right (by decide) (by omega)) (by decide), Nat.pow_one]
      exact Yields.pure _ _ _
    · simp only [e, decide_false, Bool.not_false, ↓reduceIte]
      exact Yields.pure _ _ _

/-- The loop runs from `incr = 2 ^ (k - 1)` down to `huff`'s highest clear bit. -/
theorem scan_loop_yields (h K F : Nat) (H : Mem → Prop) (body : UInt32 → M (Step UInt32)) (hK : K < F)
    (hb : ∀ k, k ≤ K → Yields F (body (UInt32.ofNat (2 ^ k / 2)))
      (if k ≠ 0 ∧ h / 2 ^ (k - 1) % 2 = 1 then .next (UInt32.ofNat (2 ^ (k - 1) / 2))
       else .done 0 (UInt32.ofNat (2 ^ k / 2))) H) :
    Yields F (Wado.loop (UInt32.ofNat (2 ^ K / 2)) body) (0, UInt32.ofNat (2 ^ scan h K / 2)) H := by
  have : ∀ k, k ≤ K → ∀ G, k < G →
      Yields F (loopN body G (UInt32.ofNat (2 ^ k / 2))) (0, UInt32.ofNat (2 ^ scan h k / 2)) H := by
    intro k
    induction k with
    | zero =>
      intro hk G hG mem hm
      obtain ⟨G, rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
      have := hb 0 hk mem hm
      simp only [ne_eq, not_true_eq_false, false_and, ↓reduceIte] at this
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, this]
      rfl
    | succ j ih =>
      intro hk G hG mem hm
      obtain ⟨G, rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
      have := hb (j + 1) hk mem hm
      simp only [ne_eq, Nat.add_one_ne_zero, not_false_eq_true, true_and, Nat.add_sub_cancel] at this
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, scan]
      by_cases e : h / 2 ^ j % 2 = 1
      · simp only [e, ↓reduceIte] at this
        rw [this]
        simp only [show ¬ (h / 2 ^ j % 2 = 0) by omega, ↓reduceIte]
        exact ih (by omega) G (by omega) mem hm
      · simp only [e, ↓reduceIte] at this
        rw [this]
        simp only [show h / 2 ^ j % 2 = 0 by omega, ↓reduceIte]
        rfl
  intro mem hm
  exact this K (Nat.le_refl K) F hK mem hm

end TranslatedInflateTableRun
