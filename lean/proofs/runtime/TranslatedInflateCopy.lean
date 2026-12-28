import Translated.Deflate
import Wado.Lemmas

/-!
# Copying bytes between a GC array and linear memory

`decompress` copies its input list into linear memory with
`gc_array_to_memory`, and its output back into a list with
`memory_to_byte_list`. `to_memory_runs` proves the first copies every byte and
touches nothing else, and `to_list_returns` that the second copies every byte
and leaves memory as it was.
-/

open Wado Translated

namespace TranslatedInflateCopy

theorem cast_u8_i32 (x : UInt8) : (Wado.cast x : Int32) = Int32.ofNat x.toNat := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.ofInt_eq_ofNat]

theorem i32_le_sub (a b c : Nat) (ha : a < 2 ^ 30) (hb : b < 2 ^ 30) (hc : c < 2 ^ 30) :
    (Int32.ofNat a ≤ Int32.ofNat b - Int32.ofNat c) ↔ a + c ≤ b := by
  rw [Int32.le_iff_toInt_le, Int32.toInt_sub]
  simp only [Int32.toInt_ofNat_of_lt (show a < 2 ^ 31 by omega), Int32.toInt_ofNat_of_lt (show b < 2 ^ 31 by omega),
    Int32.toInt_ofNat_of_lt (show c < 2 ^ 31 by omega)]
  rw [Int.bmod_eq_of_le (by omega) (by omega)]
  omega

theorem get_u8 (arr : Array UInt8) (k : Nat) (hk : k < arr.size) (hk31 : k < 2 ^ 31) :
    Builtin.array_get_value (β := UInt8) arr (Int32.ofNat k) = pure arr[k]! := by
  simp (disch := omega) only [Builtin.array_get_value, Int32.toInt_ofNat_of_lt,
    Int.toNat_natCast, getElem?_pos arr k hk, getElem!_pos arr k hk, i32_lit, i32_lt, Nat.not_lt_zero,
    ↓reduceIte]
  rfl

theorem splat_byte (x : UInt8) :
    Builtin.i8x16_splat (Wado.cast x) = pure (V128.ofLanes 8 fun _ => ((x.toNat : Nat) : Int)) := by
  simp only [Builtin.i8x16_splat, cast_u8_i32, Int32.toInt_ofNat_of_lt (show x.toNat < 2 ^ 31 by
    have := UInt8.toNat_lt x; omega)]

theorem replace_byte (k : Nat) (hk : k < 16) (c : Nat → Nat) (x : UInt8) :
    Builtin.i8x16_replace_lane (Int32.ofNat k) (V128.ofLanes 8 fun i => (c i : Int)) (Wado.cast x)
      = pure (V128.ofLanes 8 fun i => ((if i = k then x.toNat else c i : Nat) : Int)) := by
  simp only [Builtin.i8x16_replace_lane, address, show (Int32.ofNat k).toBitVec.toNat = k % 2 ^ 32 from rfl,
    Nat.mod_eq_of_lt (show k < 2 ^ 32 by omega), cast_u8_i32,
    Int32.toInt_ofNat_of_lt (show x.toNat < 2 ^ 31 by have := UInt8.toNat_lt x; omega)]
  congr 1
  apply ofLanes_congr
  intro i hi
  by_cases h : i = k
  · simp [h]
  · simp only [beq_iff_eq, h, ↓reduceIte, lane_ofLanes 8 _ rfl i hi, toNat_emod,
      Int.emod_emod_of_dvd _ (Int.dvd_refl _)]

theorem lanes_bytes (c : Nat → Nat) (hc : ∀ i, c i < 2 ^ 8) :
    Bits.toNat (V128.ofLanes 8 fun i => (c i : Int)) = digits 8 c 16 := by
  rw [ofLanes_digits 8 c hc]
  show (BitVec.ofNat 128 _).toNat = _
  rw [BitVec.toNat_ofNat, Nat.mod_eq_of_lt (digits_lt 8 c hc 16)]

theorem cast_u8_i64_nat (x : UInt8) : (Wado.cast x : Int64).toBitVec.toNat = x.toNat := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int64.ofInt_eq_ofNat]
  rw [Int64.toBitVec_ofNat', BitVec.toNat_ofNat]
  have := UInt8.toNat_lt x
  omega

/-- A byte or-ed in above the bits `acc` holds adds. -/
theorem i64_or_byte (acc : Int64) (a k : Nat) (s : Int64) (hacc : acc.toBitVec.toNat = a) (ha : a < 2 ^ k)
    (hs : s.toBitVec.smod 64 = BitVec.ofNat 64 k) (hk : k + 8 ≤ 64) (x : UInt8) :
    (acc ||| (Wado.cast x : Int64) <<< s).toBitVec.toNat = x.toNat * 2 ^ k + a := by
  have hx := UInt8.toNat_lt x
  have hk2 : x.toNat * 2 ^ k < 2 ^ 64 := by
    have : 2 ^ k * 2 ^ 8 ≤ 2 ^ 64 := by rw [← Nat.pow_add]; exact Nat.pow_le_pow_right (by decide) hk
    have := Nat.mul_lt_mul_of_pos_left hx (Nat.two_pow_pos k)
    rw [Nat.mul_comm]; omega
  rw [Int64.toBitVec_or, BitVec.toNat_or, Int64.toBitVec_shiftLeft, hs, BitVec.shiftLeft_eq', BitVec.toNat_shiftLeft,
    hacc, cast_u8_i64_nat, BitVec.toNat_ofNat, Nat.mod_eq_of_lt (show k < 2 ^ 64 by omega), Nat.shiftLeft_eq,
    Nat.mod_eq_of_lt hk2, Nat.or_comm, Nat.mul_comm, Nat.two_pow_add_eq_or_of_lt ha]

/-- The word `gc_array_to_memory` assembles from eight bytes, least
significant first. -/
theorem word_bytes (c : Nat → UInt8) :
    Bits.toNat ((Wado.cast (c 0) : Int64) ||| (Wado.cast (c 1) : Int64) <<< 8 ||| (Wado.cast (c 2) : Int64) <<< 16 |||
      (Wado.cast (c 3) : Int64) <<< 24 ||| (Wado.cast (c 4) : Int64) <<< 32 ||| (Wado.cast (c 5) : Int64) <<< 40 |||
      (Wado.cast (c 6) : Int64) <<< 48 ||| (Wado.cast (c 7) : Int64) <<< 56)
      = digits 8 (fun k => (c k).toNat) 8 := by
  have hc : ∀ k, (c k).toNat < 2 ^ 8 := fun k => UInt8.toNat_lt _
  have h0 := hc 0
  have h1 := hc 1
  have h2 := hc 2
  have h3 := hc 3
  have h4 := hc 4
  have h5 := hc 5
  have h6 := hc 6
  show (Int64.toBitVec _).toNat = _
  rw [i64_or_byte _ _ 56 _ (i64_or_byte _ _ 48 _ (i64_or_byte _ _ 40 _ (i64_or_byte _ _ 32 _ (i64_or_byte _ _ 24 _
      (i64_or_byte _ _ 16 _ (i64_or_byte _ _ 8 _ (cast_u8_i64_nat (c 0)) h0 (by decide) (by decide) _)
      (by omega) (by decide) (by decide) _) (by omega) (by decide) (by decide) _) (by omega) (by decide) (by decide) _)
      (by omega) (by decide) (by decide) _) (by omega) (by decide) (by decide) _) (by omega) (by decide) (by decide) _]
  rw [show (8 : Nat) = 0 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 from rfl]
  simp only [digits_succ, show digits 8 (fun k => (c k).toNat) 0 = 0 from rfl]
  omega

/-- A byte written from the low byte of `n` reads back as `c t`, where `n` has
the bytes `c`. -/
theorem byte_digits (c : Nat → Nat) (hc : ∀ i, c i < 2 ^ 8) (w t : Nat) (ht : t < w) :
    UInt8.ofNat (digits 8 c w / 256 ^ t) = UInt8.ofNat (c t) := by
  rw [show (256 : Nat) ^ t = 2 ^ (8 * t) by rw [Nat.pow_mul]]
  apply UInt8.toNat_inj.mp
  rw [UInt8.toNat_ofNat', UInt8.toNat_ofNat', digits_get 8 c hc w t ht, Nat.mod_eq_of_lt (hc t)]

/-- The first `q` of `data`'s bytes copied to `P`, in memory that differs from
`mem0` only within the `len` bytes from `P`. -/
def Copied (P : Nat) (data : ByteArray) (q len : Nat) (mem0 mem : Mem) : Prop :=
  Holds P data 0 q mem ∧ Touched P len mem0 mem ∧ P + len ≤ mem0.bytes.size ∧ P + len ≤ mem0.written.size

/-- A store of `data`'s next `w` bytes copies them. -/
theorem store_step [Bits α] (v : α) (P q w len : Nat) (data : ByteArray) (mem0 : Mem) (F : Nat)
    (hw : Bits.width α = w) (hv : Bits.toNat v = digits 8 (fun k => data[q + k]!.toNat) w) (hq : q + w ≤ len)
    (hP : P + len < 2 ^ 32) :
    Runs F (Builtin.store (Int32.ofNat (P + q)) v) () (Copied P data q len mem0) (Copied P data (q + w) len mem0) := by
  have ha : address (Int32.ofNat (P + q)) = P + q := address_ofNat (by omega)
  refine (store_runs _ v F _ fun mem ⟨_, ⟨h1, h2, _⟩, h3, h4⟩ => by rw [ha, hw, h1, h2]; omega).mono
    (fun _ h => h) fun mem' ⟨mem, ⟨hh, ht, h3, h4⟩, hs⟩ => ?_
  rw [ha, hw, hv] at hs
  obtain ⟨s1, s2, s3, s4, s5, sj⟩ := hs
  obtain ⟨t1, t2, t3, t4, t5, tj⟩ := ht
  refine ⟨⟨by omega, by omega, fun k _ hk => ?_⟩, ⟨s1.trans t1, s2.trans t2, s3.trans t3, s4.trans t4, s5.trans t5,
    fun j hj => ?_⟩, h3, h4⟩
  · have := sj (P + k)
    by_cases hkq : k < q
    · simp only [show ¬ (P + q ≤ P + k ∧ P + k < P + q + w) by omega, ↓reduceIte] at this
      rw [this.1, this.2]
      exact hh.2.2 k (Nat.zero_le _) hkq
    · simp only [show P + q ≤ P + k ∧ P + k < P + q + w by omega, and_self, ↓reduceIte,
        byte_digits _ (fun i => UInt8.toNat_lt _) w _ (show P + k - (P + q) < w by omega),
        show q + (P + k - (P + q)) = k by omega, UInt8.ofNat_toNat] at this
      exact this
  · have := sj j
    simp only [show ¬ (P + q ≤ j ∧ j < P + q + w) by omega, ↓reduceIte] at this
    rw [this.1, this.2]
    exact tj j hj

/-- `gc_array_to_memory` copies `data`, which the array holds from `src`, to
`P`: sixteen bytes at a time, then eight, then one. -/
theorem to_memory_runs (arr : Array UInt8) (data : ByteArray) (src P F : Nat) (mem0 : Mem)
    (hd : ∀ k, k < data.size → arr[src + k]! = data[k]!) (harr : src + data.size ≤ arr.size)
    (h31 : src + data.size < 2 ^ 30) (hP : P + data.size < 2 ^ 32) (hF : data.size < F) :
    Runs F («core:rt/gc_array_to_memory» arr (Int32.ofNat src) (Int32.ofNat P) (Int32.ofNat data.size)) ()
      (Copied P data 0 data.size mem0) (Copied P data data.size data.size mem0) := by
  simp only [«core:rt/gc_array_to_memory», «core:rt/gc_array_to_memory$loop_1».eq_unfold,
    «core:rt/gc_array_to_memory$loop_2».eq_unfold]
  refine Runs.bind (loop_runs _ _ (fun i => Int32.ofNat (16 * i)) (fun i => Copied P data (16 * i) data.size mem0)
    (Copied P data (16 * (data.size / 16)) data.size mem0) (data.size / 16) F 0 (Int32.ofNat (16 * (data.size / 16)))
    rfl (by omega) ?_ ?_) ?_
  · intro i hi
    have h16 : 16 * i + 16 ≤ data.size := by omega
    simp only [i32_lit]
    simp (disch := omega) only [i32_le_sub, h16, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
    simp only [i32_add]
    simp (disch := omega) only [get_u8, pure_bind]
    rw [splat_byte, pure_bind, replace_byte 1 (by decide), pure_bind, replace_byte 2 (by decide), pure_bind,
      replace_byte 3 (by decide), pure_bind, replace_byte 4 (by decide), pure_bind, replace_byte 5 (by decide),
      pure_bind, replace_byte 6 (by decide), pure_bind, replace_byte 7 (by decide), pure_bind,
      replace_byte 8 (by decide), pure_bind, replace_byte 9 (by decide), pure_bind, replace_byte 10 (by decide),
      pure_bind, replace_byte 11 (by decide), pure_bind, replace_byte 12 (by decide), pure_bind,
      replace_byte 13 (by decide), pure_bind, replace_byte 14 (by decide), pure_bind, replace_byte 15 (by decide),
      pure_bind, ofLanes_congr 8 _ (fun k => ((data[16 * i + k]!.toNat : Nat) : Int)) fun k hk => by
        have e := hd (16 * i + k) (by have : k < 16 := hk; omega)
        rw [← Nat.add_assoc] at e
        have : k = 0 ∨ k = 1 ∨ k = 2 ∨ k = 3 ∨ k = 4 ∨ k = 5 ∨ k = 6 ∨ k = 7 ∨ k = 8 ∨ k = 9 ∨ k = 10 ∨ k = 11 ∨
          k = 12 ∨ k = 13 ∨ k = 14 ∨ k = 15 := by have : k < 16 := hk; omega
        rcases this with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;>
          (try simp only [Nat.add_zero] at e) <;> simp only [Nat.reduceEqDiff, ↓reduceIte, e, Nat.add_zero]]
    exact Runs.bind (store_step _ P (16 * i) 16 data.size data mem0 F rfl (lanes_bytes _ fun _ => UInt8.toNat_lt _) h16
      (by omega)) (Runs.pure _ _ _)
  · simp only [i32_lit]
    simp (disch := omega) only [i32_le_sub, show ¬ 16 * (data.size / 16) + 16 ≤ data.size by omega, decide_false,
      Bool.not_false, ↓reduceIte]
    exact Runs.pure _ _ _
  · have byte_loop : ∀ q, q ≤ data.size → Runs F (loop (Int32.ofNat q) fun i =>
        if (!decide (i < Int32.ofNat data.size)) = true then pure (Step.done 0 i)
        else do
          let b ← Builtin.array_get_value (β := UInt8) arr (Int32.ofNat src + i)
          Builtin.i32_store8 (Int32.ofNat P + i) b
          pure (Step.next (i + 1))) (0, Int32.ofNat data.size)
        (Copied P data q data.size mem0) (Copied P data data.size data.size mem0) := by
      intro q hq
      refine (loop_runs _ _ (fun j => Int32.ofNat (q + j)) (fun j => Copied P data (q + j) data.size mem0)
        (Copied P data data.size data.size mem0) (data.size - q) F 0 _ rfl (by omega) ?_ ?_).mono (fun _ h => h)
        (fun _ h => h)
      · intro j hj
        simp (disch := omega) only [i32_lit, i32_lt, show q + j < data.size by omega, decide_true, Bool.not_true,
          Bool.false_eq_true, ↓reduceIte, i32_add, get_u8, pure_bind]
        exact Runs.bind (store_step (α := UInt8) _ P (q + j) 1 data.size data mem0 F rfl
          (by simp [Bits.toNat, digits, hd _ (show q + j < data.size by omega)]) (by omega) (by omega)) (Runs.pure _ _ _)
      · simp (disch := omega) only [i32_lt, Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte,
          show q + (data.size - q) = data.size by omega]
        exact Runs.pure _ _ _
    simp only [i32_lit]
    by_cases h8 : 16 * (data.size / 16) + 8 ≤ data.size
    · simp (disch := omega) only [i32_le_sub, h8, decide_true, ↓reduceIte, i32_add, get_u8, pure_bind]
      refine Runs.bind (store_step _ P (16 * (data.size / 16)) 8 data.size data mem0 F rfl
        ((word_bytes fun k => arr[src + 16 * (data.size / 16) + k]!).trans (digits_congr _ _ _ _ fun k hk => by
          rw [Nat.add_assoc, hd _ (by omega)])) h8 (by omega)) ?_
      exact Runs.bind (byte_loop _ h8) (Runs.pure _ _ _)
    · simp (disch := omega) only [i32_le_sub, h8, decide_false]
      exact Runs.bind (byte_loop _ (by omega)) (Runs.pure _ _ _)

/-! ## From linear memory -/

theorem cast_i64_u8 (x : Int64) : (Wado.cast x : UInt8) = UInt8.ofNat x.toBitVec.toNat := by
  apply UInt8.toNat_inj.mp
  have h : (x.toBitVec.toInt % 256).toNat = x.toBitVec.toNat % 256 := by
    rw [BitVec.toInt_eq_toNat_bmod, show (256 : Int) = ((2 ^ 8 : Nat) : Int) by rfl, Int.bmod_def]
    split <;> omega
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt8.ofInt, Int64.toInt, Int.reducePow, UInt8.toNat_ofNat', h]
  omega

/-- The low byte of a word shifted right, arithmetically, by `k ≤ 56` bits is
the byte `k` bits up. -/
theorem shr_byte (x : Int64) (k : Nat) (s : Int64) (hs : s.toBitVec.smod 64 = BitVec.ofNat 64 k) (hk : k + 8 ≤ 64) :
    (Wado.cast (x >>> s) : UInt8) = UInt8.ofNat (x.toBitVec.toNat / 2 ^ k) := by
  rw [cast_i64_u8, Int64.toBitVec_shiftRight, hs]
  apply UInt8.toNat_inj.mp
  rw [UInt8.toNat_ofNat', UInt8.toNat_ofNat']
  apply Nat.eq_of_testBit_eq
  intro i
  rw [Nat.testBit_mod_two_pow, Nat.testBit_mod_two_pow, Nat.testBit_div_two_pow]
  by_cases hi : i < 8
  · simp only [hi, decide_true, Bool.true_and, BitVec.sshiftRight', BitVec.toNat_ofNat]
    rw [Nat.mod_eq_of_lt (show k < 2 ^ 64 by omega), ← BitVec.getLsbD, BitVec.getLsbD_sshiftRight, ← BitVec.getLsbD]
    simp only [show ¬ 64 ≤ i by omega, decide_false, Bool.not_false, Bool.true_and, show k + i < 64 by omega,
      ↓reduceIte, Nat.add_comm i k]
  · simp [hi]

theorem set_u8 (a : Array UInt8) (i : Nat) (v : UInt8) (hi : i < a.size) (h31 : i < 2 ^ 31) :
    Builtin.array_set a (Int32.ofNat i) v = pure (a.set! i v) := by
  simp (disch := omega) only [Builtin.array_set, i32_lit, i32_le, Nat.zero_le,
    Int32.toInt_ofNat_of_lt, Int.toNat_natCast, hi, and_self, ↓reduceIte]
  rfl

/-- The first `j` of `out`'s bytes, then zeros, to `out`'s length. -/
def pre (out : ByteArray) (j : Nat) : Array UInt8 :=
  ((List.range out.size).map fun k => if k < j then out[k]! else 0).toArray

theorem pre_size (out : ByteArray) (j : Nat) : (pre out j).size = out.size := by simp [pre]

theorem pre_zero (out : ByteArray) : pre out 0 = Array.replicate out.size 0 := by
  apply Array.ext
  · simp [pre]
  · intro k h1 h2; simp [pre]

theorem pre_full (out : ByteArray) : pre out out.size = out.data := by
  apply Array.ext
  · rw [pre_size]; rfl
  · intro k h1 h2
    simp only [pre, List.getElem_toArray, List.getElem_map, List.getElem_range]
    simp only [pre_size] at h1
    simp only [h1, ↓reduceIte, getElem!_pos out k h1]
    rfl

theorem pre_set (out : ByteArray) (j : Nat) : (pre out j).set! j out[j]! = pre out (j + 1) := by
  apply Array.ext
  · simp [pre]
  · intro k h1 h2
    simp only [Array.set!, Array.size_setIfInBounds] at h1 ⊢
    rw [Array.getElem_setIfInBounds h1]
    simp only [pre, List.getElem_toArray, List.getElem_map, List.getElem_range]
    by_cases hk : j = k
    · subst hk; simp
    · simp only [hk, ↓reduceIte]
      by_cases hk' : k < j
      · simp [hk', show k < j + 1 by omega]
      · simp [hk', show ¬ k < j + 1 by omega]

/-- The byte `t` up in a word read from bytes `c`. -/
theorem word_byte (c : Nat → Nat) (hc : ∀ i, c i < 2 ^ 8) (t : Nat) (ht : t < 8) :
    UInt8.ofNat ((Bits.ofNat (digits 8 c 8) : Int64).toBitVec.toNat / 2 ^ (8 * t)) = UInt8.ofNat (c t) := by
  have hl := digits_lt 8 c hc 8
  show UInt8.ofNat ((BitVec.ofNat 64 _).toNat / _) = _
  rw [BitVec.toNat_ofNat, Nat.mod_eq_of_lt hl]
  apply UInt8.toNat_inj.mp
  rw [UInt8.toNat_ofNat', UInt8.toNat_ofNat', digits_get 8 c hc 8 t ht, Nat.mod_eq_of_lt (hc t)]

theorem word_low (out : ByteArray) (q : Nat) :
    (Wado.cast (Bits.ofNat (digits 8 (fun k => out[q + k]!.toNat) 8) : Int64) : UInt8) = out[q]! := by
  rw [cast_i64_u8, ← Nat.div_one (Int64.toBitVec _).toNat, show 1 = 2 ^ (8 * 0) from rfl,
    word_byte _ (fun _ => UInt8.toNat_lt _) 0 (by decide), UInt8.ofNat_toNat, Nat.add_zero]

theorem word_shr (out : ByteArray) (q t : Nat) (ht : t < 8) (s : Int64) (hs : s.toBitVec.smod 64 = BitVec.ofNat 64 (8 * t)) :
    (Wado.cast ((Bits.ofNat (digits 8 (fun k => out[q + k]!.toNat) 8) : Int64) >>> s) : UInt8) = out[q + t]! := by
  rw [shr_byte _ (8 * t) s hs (by omega), word_byte _ (fun _ => UInt8.toNat_lt _) t ht, UInt8.ofNat_toNat]

theorem load_word (P q : Nat) (out : ByteArray) (F : Nat) (hq : q + 8 ≤ out.size) :
    Returns F (Builtin.i64_load (Int32.ofNat (P + q))) (Bits.ofNat (digits 8 (fun k => out[q + k]!.toNat) 8))
      (Holds P out 0 out.size) := by
  rw [← i32_add]
  exact load_returns (α := Int64) P q out 0 out.size F (Nat.zero_le _) hq (by decide)

theorem load_byte (P q : Nat) (out : ByteArray) (F : Nat) (hq : q < out.size) :
    Returns F (Builtin.i32_load8_u (Int32.ofNat (P + q))) out[q]! (Holds P out 0 out.size) := by
  rw [← i32_add]
  exact load_u8_returns P q out 0 out.size F (Nat.zero_le _) hq

/-- The fresh array of `out.size` bytes. -/
theorem array_new_pre (out : ByteArray) (hs : out.size < 2 ^ 31) :
    Builtin.array_new (α := UInt8) (Int32.ofNat out.size) = pure (pre out 0) := by
  rw [pre_zero]
  simp only [Builtin.array_new, show ¬ Int32.ofNat out.size < 0 by
    rw [Int32.lt_iff_toInt_lt, Int32.toInt_ofNat_of_lt hs]; simp, ↓reduceIte,
    Int32.toInt_ofNat_of_lt hs, Int.toNat_natCast]
  rfl

/-- `memory_into_gc_array` fills a fresh array with the bytes memory holds,
eight at a time, then one, and leaves memory as it was. -/
theorem into_gc_returns (out : ByteArray) (P F : Nat) (hs : out.size < 2 ^ 30) (hF : out.size < F) :
    Returns F («core:rt/memory_into_gc_array» (pre out 0) 0 (Int32.ofNat P) (Int32.ofNat out.size))
      ((), out.data) (Holds P out 0 out.size) := by
  simp only [«core:rt/memory_into_gc_array»,
    «core:rt/memory_into_gc_array$loop_1».eq_unfold, «core:rt/memory_into_gc_array$loop_2».eq_unfold]
  refine Returns.bind (loop_returns _ _ (fun j => (pre out (8 * j), Int32.ofNat (8 * j))) (out.size / 8) F rfl
    (by omega) ?_ ?_) ?_
  · intro j hj
    have h8 : 8 * j + 8 ≤ out.size := by omega
    simp only [i32_lit]
    simp (disch := omega) only [i32_le_sub, h8, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte, i32_add,
      Nat.zero_add]
    refine Returns.bind (load_word P (8 * j) out F h8) ?_
    rw [word_low, word_shr out _ 1 (by decide) _ (by decide), word_shr out _ 2 (by decide) _ (by decide),
      word_shr out _ 3 (by decide) _ (by decide), word_shr out _ 4 (by decide) _ (by decide),
      word_shr out _ 5 (by decide) _ (by decide), word_shr out _ 6 (by decide) _ (by decide),
      word_shr out _ 7 (by decide) _ (by decide)]
    simp (disch := (try simp only [pre_size]); omega) only [set_u8, pure_bind, pre_set]
    rw [show 8 * (j + 1) = 8 * j + 7 + 1 by omega]
    exact Returns.pure _ _ _
  · simp only [i32_lit]
    simp (disch := omega) only [i32_le_sub, show ¬ 8 * (out.size / 8) + 8 ≤ out.size by omega, decide_false,
      Bool.not_false, ↓reduceIte]
    exact Returns.pure _ _ _
  · have hr : 8 * (out.size / 8) + (out.size - 8 * (out.size / 8)) = out.size := by omega
    refine Returns.bind (loop_returns _ _ (fun j => (pre out (8 * (out.size / 8) + j),
      Int32.ofNat (8 * (out.size / 8) + j))) (out.size - 8 * (out.size / 8)) F rfl (by omega) ?_ ?_) ?_
    · intro j hj
      simp only [i32_lit]
      simp (disch := omega) only [i32_lt, show 8 * (out.size / 8) + j < out.size by omega, decide_true,
        Bool.not_true, Bool.false_eq_true, ↓reduceIte, i32_add, Nat.zero_add]
      refine Returns.bind (load_byte P _ out F (by omega)) ?_
      simp (disch := (try simp only [pre_size]); omega) only [set_u8, pure_bind, pre_set]
      exact Returns.pure _ _ _
    · simp (disch := omega) only [i32_lt, hr, Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
      exact Returns.pure _ _ _
    · simp only [hr, pre_full]
      exact Returns.pure _ _ _

/-- `memory_to_byte_list` makes the list of the bytes memory holds. -/
theorem to_list_returns (out : ByteArray) (P F : Nat) (hs : out.size < 2 ^ 30) (hF : out.size < F) :
    Returns F («core:rt/memory_to_byte_list» (Int32.ofNat P) (Int32.ofNat out.size))
      ({ repr := out.data, used := Int32.ofNat out.size } : «core:prelude/list.wado/List<u8>»)
      (Holds P out 0 out.size) := by
  simp only [«core:rt/memory_to_byte_list», «core:rt/memory_to_gc_array», array_new_pre out (by omega), pure_bind,
    bind_assoc, «core:prelude/list.wado/core:prelude/list.wado/List<u8>::internal_from_raw»]
  exact Returns.bind (into_gc_returns out P F hs hF) (Returns.pure _ _ _)

end TranslatedInflateCopy
