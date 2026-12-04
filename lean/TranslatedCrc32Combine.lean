import Translated.Zlib
import Zlib.Checksum
import Wado.Lemmas
import TranslatedCrc32

/-!
# `core:zlib`'s `crc32_combine`, as `wado lean` translates it

A bit step of the CRC is linear over XOR, so the CRC of `x ++ y` is that of
`y` XOR that of `x` taken through `8 * y.size` steps over zero bits
(`crc32_append`). The translation keeps such operators as 32-word matrices over
GF(2), a row for each bit's image: `times_yields` proves multiplying applies
the operator, and `square_yields` that squaring composes it with itself. Its
loop squares from the operator for 4 bits, applying the one for 8 * 4^p and
16 * 4^p bits where bits `2p` and `2p + 1` of the length are set.
-/

open Wado Translated TranslatedCrc32

namespace TranslatedCrc32Combine

/-! ## The CRC of a concatenation -/

theorem bits_add (a b : Nat) (c : UInt32) : bits (a + b) c = bits b (bits a c) := by
  induction b with
  | zero => rfl
  | succ b ih => rw [← Nat.add_assoc, bits, ih]; rfl

theorem bits_xor (n : Nat) (a b : UInt32) : bits n (a ^^^ b) = bits n a ^^^ bits n b := by
  induction n with
  | zero => rfl
  | succ n ih => rw [bits, ih, Zlib.crcBit_xor]; rfl

/-- Proves an equation between XORs of the same words in another order. -/
macro "xor_ac" : tactic => `(tactic| (
  apply UInt32.toBitVec_inj.mp
  simp only [UInt32.toBitVec_xor]
  ext i hi
  simp only [BitVec.getElem_xor]
  simp [Bool.xor_comm, Bool.xor_left_comm]))

/-- The register after `n` bytes from `s ^^^ d` is the one from `s`, XOR `d`
taken through `8 * n` bit steps. -/
theorem feed_xor (y : ByteArray) (n q : Nat) (s d : UInt32) :
    go Zlib.crcByteSpec y n q (s ^^^ d) = go Zlib.crcByteSpec y n q s ^^^ bits (8 * n) d := by
  induction n with
  | zero => rfl
  | succ n ih =>
    rw [go_succ, go_succ, ih, Nat.mul_succ, bits_add]
    simp only [Zlib.crcByteSpec]
    generalize go Zlib.crcByteSpec y n q s = A
    generalize bits (8 * n) d = D
    rw [show A ^^^ D ^^^ y[q + n]!.toUInt32 = (A ^^^ y[q + n]!.toUInt32) ^^^ D by xor_ac,
      Zlib.crcBit8_xor]
    rfl

theorem crc32_append (x y : ByteArray) :
    Zlib.crc32 (x ++ y) = bits (8 * y.size) (Zlib.crc32 x) ^^^ Zlib.crc32 y := by
  simp only [Zlib.crc32_eq_spec, Zlib.crc32Spec, foldl_go, go_append]
  generalize go Zlib.crcByteSpec x x.size 0 0xFFFFFFFF = r
  have h := feed_xor y y.size 0 0xFFFFFFFF (r ^^^ 0xFFFFFFFF)
  rw [show (0xFFFFFFFF : UInt32) ^^^ (r ^^^ 0xFFFFFFFF) = r by xor_ac] at h
  rw [h]
  generalize go Zlib.crcByteSpec y y.size 0 0xFFFFFFFF = t
  generalize bits (8 * y.size) (r ^^^ 0xFFFFFFFF) = u
  xor_ac

/-! ## Lists of 32 words -/

/-- Words `0` to `i - 1` of `g`, and the rest of `a`. -/
def mix (a : Array UInt32) (g : Nat → UInt32) (i : Nat) : Array UInt32 :=
  ((List.range 32).map fun k => if k < i then g k else a[k]!).toArray

theorem mix_size (a : Array UInt32) (g : Nat → UInt32) (i : Nat) : (mix a g i).size = 32 := by
  simp [mix]

theorem mix_zero (a : Array UInt32) (ha : a.size = 32) (g : Nat → UInt32) : mix a g 0 = a := by
  apply Array.ext
  · simp [mix, ha]
  · intro j h1 h2
    simp [mix, getElem!_pos a j h2]

theorem mix_set (a : Array UInt32) (g : Nat → UInt32) (i : Nat) :
    (mix a g i).set! i (g i) = mix a g (i + 1) := by
  apply Array.ext
  · simp [mix]
  · intro j h1 h2
    simp only [Array.set!]
    rw [Array.getElem_setIfInBounds (by rw [mix_size] at h2 ⊢; exact h2)]
    simp only [mix, List.getElem_toArray, List.getElem_map, List.getElem_range]
    by_cases h : i = j
    · subst h; simp
    · simp only [h, ↓reduceIte]
      by_cases hj : j < i
      · simp [hj, show j < i + 1 by omega]
      · simp [hj, show ¬ j < i + 1 by omega]

/-- The matrix of a linear map: row `k` is the image of bit `k`. -/
def Mat (f : UInt32 → UInt32) : Table :=
  { repr := mix #[] (fun k => f (UInt32.ofNat (2 ^ k))) 32, used := Int32.ofNat 32 }

theorem mix_full (a : Array UInt32) (f : UInt32 → UInt32) :
    ({ repr := mix a (fun k => f (UInt32.ofNat (2 ^ k))) 32, used := Int32.ofNat 32 } : Table)
      = Mat f := by
  simp only [Mat, mix]
  congr 2

theorem get_yields (r : Array UInt32) (hr : r.size = 32) (i F : Nat) (hi : i < 32)
    (H : Mem → Prop) :
    Yields F
      («core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
        { repr := r, used := Int32.ofNat 32 } (Int32.ofNat i))
      r[i]! H := by
  simp (disch := omega) only [
    «core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u32>::len», i32_lit, i32_lt, i32_le,
    Nat.zero_le, hi, decide_true, Bool.and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    pure_bind, Builtin.array_get_value, Int32.toInt_ofNat_of_lt, Int.toNat_natCast,
    Nat.not_lt_zero, getElem?_pos r i (by omega), getElem!_pos r i (by omega)]
  exact Yields.pure _ _ _

theorem set_yields (r : Array UInt32) (hr : r.size = 32) (i F : Nat) (hi : i < 32) (v : UInt32)
    (H : Mem → Prop) :
    Yields F
      («core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
        { repr := r, used := Int32.ofNat 32 } (Int32.ofNat i) v)
      ((), ({ repr := r.set! i v, used := Int32.ofNat 32 } : Table)) H := by
  simp (disch := omega) only [«core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
    «core:prelude/array.wado/Array<u32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
    i32_lit, i32_lt, i32_le, Nat.zero_le, hi, decide_true, Bool.and_true, Builtin.array_set,
    Int32.toInt_ofNat_of_lt, Int.toNat_natCast, hr, and_true, Bool.not_true,
    Bool.false_eq_true, ↓reduceIte, pure_bind, show ∀ x : UInt32, Slot.write x = x from fun _ => rfl]
  exact Yields.pure _ _ _

theorem mat_get (f : UInt32 → UInt32) (i : Nat) (hi : i < 32) :
    (Mat f).repr[i]! = f (UInt32.ofNat (2 ^ i)) := by
  simp [Mat, mix, hi]

/-! ## Matrix times vector -/

def Linear (f : UInt32 → UInt32) : Prop := ∀ a b, f (a ^^^ b) = f a ^^^ f b

theorem Linear.zero {f : UInt32 → UInt32} (lin : Linear f) : f 0 = 0 := by
  have := lin 0 0
  rw [UInt32.xor_self, UInt32.xor_self] at this
  exact this

/-- How many bits `n` takes. -/
def bitLen (n : Nat) : Nat := if n = 0 then 0 else n.log2 + 1

theorem lt_bitLen (n : Nat) : n < 2 ^ bitLen n := by
  unfold bitLen; split
  · simp_all
  · exact Nat.lt_log2_self

theorem le_of_lt_bitLen (n i : Nat) (h : i < bitLen n) : 2 ^ i ≤ n := by
  unfold bitLen at h; split at h
  · omega
  · exact Nat.le_trans (Nat.pow_le_pow_right (by decide) (by omega)) (Nat.log2_self_le ‹_›)

theorem bitLen_le (n : Nat) (h : n < 2 ^ 32) : bitLen n ≤ 32 := by
  unfold bitLen; split
  · omega
  · have := (Nat.log2_lt ‹_›).mpr h; omega

theorem times_yields (f : UInt32 → UInt32) (lin : Linear f) (v : UInt32) (F : Nat) (hF : 32 < F)
    (H : Mem → Prop) : Yields F (gf2_matrix_times (Mat f) v) (f v) H := by
  have hv := v.toNat_lt
  generalize hN : v.toNat = N at hv
  have hk := bitLen_le N hv
  have hlt := lt_bitLen N
  simp only [gf2_matrix_times]
  refine Yields.bind (loop_yields _ _
    (fun i => (f (UInt32.ofNat (N % 2 ^ i)), UInt32.ofNat (N / 2 ^ i), Int32.ofNat i)) (bitLen N) F
    (by simp [← hN]; rw [Nat.mod_one]; exact lin.zero.symm) (by omega) ?_ ?_) ?_
  · intro i hi
    have hle := le_of_lt_bitLen N i hi
    have hq : N / 2 ^ i < 2 ^ 32 := Nat.lt_of_le_of_lt (Nat.div_le_self _ _) hv
    have hq0 : N / 2 ^ i ≠ 0 := by
      rw [Ne, Nat.div_eq_zero_iff_lt (Nat.two_pow_pos i)]; omega
    have hb := Nat.mod_lt (N / 2 ^ i) (show 2 > 0 by decide)
    simp (disch := omega) only [u32_lit, u32_beq, u32_and_one, hq0, decide_false, bne,
      Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
    have hmod := Nat.mod_pow_succ (x := N) (b := 2) (k := i)
    have hlow := Nat.mod_lt N (Nat.two_pow_pos i)
    have next : UInt32.ofNat (N / 2 ^ i) >>> UInt32.ofNat 1 = UInt32.ofNat (N / 2 ^ (i + 1)) := by
      rw [u32_shr _ _ hq (by decide), Nat.div_div_eq_div_mul, ← Nat.pow_succ]
    simp only [next, i32_lit, i32_add]
    rcases Nat.mod_two_eq_zero_or_one (N / 2 ^ i) with hbit | hbit
    · simp only [hbit, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
      refine Yields.pure_of_eq ?_
      simp only [hmod, hbit, Nat.mul_zero, Nat.add_zero]
    · simp only [hbit, show (1 = 0) = False from by decide, decide_false, Bool.not_false,
        ↓reduceIte]
      refine Yields.bind (get_yields _ (mix_size _ _ _) i F (by omega) H) ?_
      refine Yields.pure_of_eq ?_
      rw [show (mix #[] (fun k => f (UInt32.ofNat (2 ^ k))) 32)[i]! = f (UInt32.ofNat (2 ^ i))
          from mat_get f i (by omega), ← lin, ← u32_add_two_pow _ _ hlow (by omega), hmod, hbit,
        Nat.mul_one]
  · simp only [Nat.div_eq_of_lt hlt, u32_lit, bne_self_eq_false, Bool.not_false, ↓reduceIte]
    exact Yields.pure _ _ _
  · refine Yields.pure_of_eq ?_
    rw [Nat.mod_eq_of_lt hlt, ← hN, UInt32.ofNat_toNat]

/-- Squaring the matrix of `f` into any list of 32 words gives that of `f ∘ f`. -/
theorem square_yields (a : Array UInt32) (ha : a.size = 32) (f : UInt32 → UInt32)
    (lin : Linear f) (F : Nat) (hF : 32 < F) (H : Mem → Prop) :
    Yields F (gf2_matrix_square { repr := a, used := Int32.ofNat 32 } (Mat f))
      ((), Mat fun v => f (f v)) H := by
  simp only [gf2_matrix_square]
  let part (j : Nat) : Table :=
    { repr := mix a (fun k => f (f (UInt32.ofNat (2 ^ k)))) j, used := Int32.ofNat 32 }
  refine Yields.bind (loop_yields _ _ (fun j => (part j, Int32.ofNat j)) 32 F
    (by simp only [part, mix_zero a ha]; rfl) hF ?_ ?_) ?_
  · intro j hj
    simp (disch := omega) only [i32_lit, i32_lt, hj, decide_true, Bool.not_true,
      Bool.false_eq_true, ↓reduceIte, i32_add]
    refine Yields.bind (get_yields _ (mix_size _ _ _) j F hj H) ?_
    rw [show (mix #[] (fun k => f (UInt32.ofNat (2 ^ k))) 32)[j]! = f (UInt32.ofNat (2 ^ j))
      from mat_get f j hj]
    refine Yields.bind (times_yields f lin _ F hF H) ?_
    refine Yields.bind (set_yields _ (mix_size _ _ _) j F hj _ H) ?_
    refine Yields.pure_of_eq ?_
    rw [mix_set a (fun k => f (f (UInt32.ofNat (2 ^ k)))) j]
  · simp (disch := omega) only [i32_lit, i32_lt, Nat.lt_irrefl, decide_false, Bool.not_false,
      ↓reduceIte]
    exact Yields.pure _ _ _
  · exact Yields.pure_of_eq (congrArg (Prod.mk ()) (mix_full a fun v => f (f v)))

theorem square_bits (a : Array UInt32) (ha : a.size = 32) (m F : Nat) (hF : 32 < F)
    (H : Mem → Prop) :
    Yields F (gf2_matrix_square { repr := a, used := Int32.ofNat 32 } (Mat (bits m)))
      ((), Mat (bits (2 * m))) H := by
  have : (fun v => bits m (bits m v)) = bits (2 * m) := by
    funext v; rw [Nat.two_mul, bits_add]
  exact this ▸ square_yields a ha (bits m) (bits_xor m) F hF H

/-! ## The operator for one zero bit -/

theorem crcBit_two_pow (i : Nat) (hi : i < 31) :
    Zlib.crcBit (UInt32.ofNat (2 ^ (i + 1))) = UInt32.ofNat (2 ^ i) := by
  have hp : 2 ^ (i + 1) < 2 ^ 32 := Nat.pow_lt_pow_right (by decide) (by omega)
  have h2 : 2 ^ (i + 1) % 2 = 0 := by rw [Nat.pow_succ, Nat.mul_mod_left]
  simp only [Zlib.crcBit, u32_lit]
  rw [u32_and_one, h2, u32_beq 0 1 (by decide) (by decide), u32_shr _ 1 hp (by decide),
    Nat.pow_succ, Nat.pow_one, Nat.mul_div_cancel _ (show 0 < 2 by decide)]
  rfl

/-- The rows `odd` holds as the loop that fills it runs. -/
def oddRows (i : Nat) : Table :=
  { repr := mix (Array.replicate 32 0) (fun k => Zlib.crcBit (UInt32.ofNat (2 ^ k))) i,
    used := Int32.ofNat 32 }

theorem state_eq (a a' b b' c c' d d' : Nat) (c1 : UInt32) (ha : a = a') (hb : b = b')
    (hc : c = c') (hd : d = d') :
    (Mat (bits a), Mat (bits b), bits c c1, Int32.ofNat d)
      = (Mat (bits a'), Mat (bits b'), bits c' c1, Int32.ofNat d') := by
  subst ha hb hc hd; rfl

/-- Runs the squarings and products of a pass of `crc32_combine`'s loop. -/
macro "steps" : tactic => `(tactic| repeat (first
  | refine Yields.bind (square_bits _ (mix_size _ _ _) _ _ (by omega) _) ?_
  | refine Yields.bind (times_yields _ (bits_xor _) _ _ (by omega) _) ?_))

/-- What `crc32_combine` computes for a length `L` past zero. -/
theorem combine_yields (c1 c2 : UInt32) (L F : Nat) (hL : 0 < L) (hL' : L < 2 ^ 31) (hF : 32 < F)
    (H : Mem → Prop) :
    Yields F (crc32_combine c1 c2 (Int32.ofNat L)) (bits (8 * L) c1 ^^^ c2) H := by
  simp (disch := omega) only [crc32_combine, i32_lit, i32_le, show ¬ L ≤ 0 by omega,
    decide_false, Bool.false_eq_true, ↓reduceIte]
  refine Yields.bind (filled_yields 32 F (by decide) H) ?_
  refine Yields.bind (filled_yields 32 F (by decide) H) ?_
  refine Yields.bind (set_yields _ (by simp) 0 F (by decide) _ H) ?_
  refine Yields.bind (loop_yields _ _
    (fun i => (oddRows (i + 1), UInt32.ofNat (2 ^ i), Int32.ofNat (i + 1))) 31 F ?_ (by omega)
    ?_ ?_) ?_
  · simp only [oddRows]
    rw [← mix_set _ _ 0, mix_zero _ (by simp)]
    rfl
  · intro i hi
    simp (disch := omega) only [i32_lt, show i + 1 < 32 by omega, decide_true, Bool.not_true,
      Bool.false_eq_true, ↓reduceIte, oddRows]
    refine Yields.bind (set_yields _ (mix_size _ _ _) (i + 1) F (by omega) _ H) ?_
    refine Yields.pure_of_eq ?_
    rw [← crcBit_two_pow i hi, mix_set, crcBit_two_pow i hi]
    simp only [u32_lit, u32_shl _ 1 (by decide), ← Nat.pow_succ, i32_add]
  · simp (disch := omega) only [i32_lt, Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
    exact Yields.pure _ _ _
  simp only [oddRows]
  rw [mix_full _ Zlib.crcBit, show Mat Zlib.crcBit = Mat (bits 1) from rfl]
  refine Yields.bind (square_bits _ (by simp) 1 F hF H) ?_
  refine Yields.bind (square_bits _ (mix_size _ _ _) (2 * 1) F hF H) ?_
  have hq : ∀ p, L / 4 ^ p < 2 ^ 31 := fun p => Nat.lt_of_le_of_lt (Nat.div_le_self _ _) hL'
  have hshr : ∀ n, n < 2 ^ 31 → Int32.ofNat n >>> Int32.ofNat 1 = Int32.ofNat (n / 2) :=
    fun n h => by rw [i32_shr n 1 h (by decide), Nat.pow_one]
  have hlen := lt_bitLen L
  have hk := bitLen_le L (by omega)
  have pow4 : ∀ j, 2 ^ (2 * j) = 4 ^ j := fun j => Nat.pow_mul 2 2 j
  refine Yields.bind (loop_exits _ _
    (fun p => (Mat (bits (2 * 4 ^ p)), Mat (bits (4 * 4 ^ p)), bits (8 * (L % 4 ^ p)) c1,
      Int32.ofNat (L / 4 ^ p))) ((bitLen L - 1) / 2) F
    (if bitLen L % 2 = 1 then
      (Mat (bits (8 * 4 ^ ((bitLen L - 1) / 2))), Mat (bits (4 * 4 ^ ((bitLen L - 1) / 2))),
        bits (8 * L) c1, Int32.ofNat 0)
    else
      (Mat (bits (8 * 4 ^ ((bitLen L - 1) / 2))), Mat (bits (16 * 4 ^ ((bitLen L - 1) / 2))),
        bits (8 * L) c1, Int32.ofNat 0))
    (by simp [Nat.mod_one]; rfl) (by omega) ?_ ?_) ?_
  · intro p hp
    dsimp only
    have h4 : 4 * 4 ^ p ≤ L := by
      have := le_of_lt_bitLen L (2 * (p + 1)) (by omega)
      rwa [pow4, Nat.pow_succ, Nat.mul_comm] at this
    have hP : 0 < 4 ^ p := Nat.pos_of_ne_zero (by simp)
    have hm : L % 4 ^ (p + 1) = L % 4 ^ p + 4 ^ p * (L / 4 ^ p % 4) := by
      rw [Nat.pow_succ, Nat.mod_mul]
    have hd : L / 4 ^ (p + 1) = L / 4 ^ p / 2 / 2 := by
      rw [Nat.div_div_eq_div_mul, Nat.div_div_eq_div_mul, Nat.pow_succ]
    have hq4 : 4 ≤ L / 4 ^ p := (Nat.le_div_iff_mul_le hP).mpr (by omega)
    have hqp := hq p
    generalize L / 4 ^ p = q at *
    simp (disch := omega) only [i32_and_one, hshr, bne, i32_beq,
      show (q / 2 = 0) = False by simp; omega, show (q / 2 / 2 = 0) = False by simp; omega,
      decide_false, Bool.false_eq_true, ↓reduceIte]
    refine Yields.bind (square_bits _ (mix_size _ _ _) _ F hF H) ?_
    rcases Nat.mod_two_eq_zero_or_one q with b0 | b0 <;>
    rcases Nat.mod_two_eq_zero_or_one (q / 2) with b1 | b1 <;>
    simp only [b0, b1, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte] <;>
    steps <;>
    refine Yields.pure_of_eq ?_ <;>
    simp only [← bits_add, hd, hm, show q % 4 = q % 2 + 2 * (q / 2 % 2) by omega, b0, b1] <;>
    simp only [Nat.pow_succ, Nat.zero_add, Nat.add_zero, Nat.mul_one, Nat.mul_zero] <;>
    exact congrArg Step.next (state_eq _ _ _ _ _ _ _ _ c1 (by omega) (by omega) (by omega) (by omega))
  · dsimp only
    have hb1 : 0 < bitLen L := by unfold bitLen; split <;> omega
    have hP : 0 < 4 ^ ((bitLen L - 1) / 2) := Nat.pos_of_ne_zero (by simp)
    have hlo : 4 ^ ((bitLen L - 1) / 2) ≤ L := by
      have := le_of_lt_bitLen L (2 * ((bitLen L - 1) / 2)) (by omega)
      rwa [pow4] at this
    have hdm := Nat.div_add_mod L (4 ^ ((bitLen L - 1) / 2))
    have hqp := hq ((bitLen L - 1) / 2)
    have hq1 : 1 ≤ L / 4 ^ ((bitLen L - 1) / 2) := (Nat.le_div_iff_mul_le hP).mpr (by omega)
    rcases Nat.mod_two_eq_zero_or_one (bitLen L) with hb | hb
    · have hhi : L < 4 * 4 ^ ((bitLen L - 1) / 2) := by
        rw [show bitLen L = 2 * ((bitLen L - 1) / 2 + 1) by omega, pow4, Nat.pow_succ] at hlen
        omega
      have hmid : 2 * 4 ^ ((bitLen L - 1) / 2) ≤ L := by
        have := le_of_lt_bitLen L (2 * ((bitLen L - 1) / 2) + 1) (by omega)
        rw [Nat.pow_succ, pow4] at this; omega
      have hq2 : 2 ≤ L / 4 ^ ((bitLen L - 1) / 2) := (Nat.le_div_iff_mul_le hP).mpr (by omega)
      have hq3 : L / 4 ^ ((bitLen L - 1) / 2) < 4 := (Nat.div_lt_iff_lt_mul hP).mpr (by omega)
      simp only [hb, show (0 = 1) = False by decide, ↓reduceIte]
      generalize 4 ^ ((bitLen L - 1) / 2) = P at *
      generalize L / P = q at *
      simp (disch := omega) only [i32_and_one, hshr, bne, i32_beq,
        show (q / 2 = 0) = False by simp; omega, show q / 2 / 2 = 0 by omega,
        show (q / 2 % 2 = 0) = False by simp; omega, decide_true, decide_false, Bool.not_false,
        Bool.false_eq_true, ↓reduceIte]
      refine Yields.bind (square_bits _ (mix_size _ _ _) _ F hF H) ?_
      rcases (show q = 2 ∨ q = 3 by omega) with rfl | rfl <;>
      simp only [Nat.reduceMod, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte] <;>
      steps <;>
      refine Yields.pure_of_eq ?_ <;>
      simp only [← bits_add] <;>
      exact congrArg (Step.done 0)
        (state_eq _ _ _ _ _ _ _ _ c1 (by omega) (by omega) (by omega) (by omega))
    · have hhi : L < 2 * 4 ^ ((bitLen L - 1) / 2) := by
        rw [show bitLen L = 2 * ((bitLen L - 1) / 2) + 1 by omega, Nat.pow_succ, pow4] at hlen
        omega
      have hq3 : L / 4 ^ ((bitLen L - 1) / 2) < 2 := (Nat.div_lt_iff_lt_mul hP).mpr (by omega)
      simp only [hb, ↓reduceIte]
      generalize 4 ^ ((bitLen L - 1) / 2) = P at *
      generalize L / P = q at *
      obtain rfl : q = 1 := by omega
      simp (disch := omega) only [i32_and_one, hshr, bne, i32_beq, Nat.one_mod, Nat.reduceDiv,
        decide_true, ↓reduceIte]
      refine Yields.bind (square_bits _ (mix_size _ _ _) _ F hF H) ?_
      steps
      refine Yields.pure_of_eq ?_
      simp only [← bits_add]
      exact congrArg (Step.done 0)
        (state_eq _ _ _ _ _ _ _ _ c1 (by omega) (by omega) (by omega) (by omega))
  · exact Yields.pure_of_eq (by split <;> rfl)

/-- The translated `crc32_combine`, given the CRCs of `x` and `y` and `y`'s
length, returns the CRC of `x ++ y`, and leaves memory as it was. -/
theorem crc32_combine_eq (x y : ByteArray) (hy : y.size < 2 ^ 31) (mem : Mem) (F : Nat)
    (hF : 32 < F) :
    crc32_combine (Zlib.crc32 x) (Zlib.crc32 y) (Int32.ofNat y.size) mem F
      = .ok (Zlib.crc32 (x ++ y), mem) := by
  rw [crc32_append]
  by_cases h0 : y.size = 0
  · have hy0 : Zlib.crc32 y = 0 := by
      rw [Zlib.crc32_eq_spec, Zlib.crc32Spec, foldl_go, h0, go, UInt32.xor_self]
    simp only [crc32_combine, h0, hy0, i32_lit, i32_le 0 0 (by decide) (by decide), Nat.le_refl,
      decide_true, ↓reduceIte, Nat.mul_zero, UInt32.xor_zero]
    rfl
  · exact combine_yields _ _ y.size F (by omega) hy hF (fun _ => True) mem trivial

/-- info: 'TranslatedCrc32Combine.crc32_combine_eq' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms crc32_combine_eq

end TranslatedCrc32Combine
