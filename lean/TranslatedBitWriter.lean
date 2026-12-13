import TranslatedGzipWrite
import Zlib.ContainerWrite

/-!
# `BitWriter` and `bi_reverse`, as `wado lean` translates them, write the spec's bits
-/

open Wado Translated Zlib Encode BlockWrite ContainerWrite TranslatedStep TranslatedGzipWrite

namespace TranslatedBitWriter

/-! ## Bits as numbers -/

theorem bitsVal_append (a b : List Bool) : bitsVal (a ++ b) = bitsVal a + 2 ^ a.length * bitsVal b := by
  induction a with
  | nil => simp [bitsVal]
  | cons x a ih =>
    simp only [List.cons_append, bitsVal, ih, List.length_cons, Nat.pow_succ, Nat.mul_add, Nat.add_assoc,
      Nat.mul_comm (2 ^ a.length) 2, Nat.mul_assoc]

theorem lsbBits_bitsVal : ∀ bs : List Bool, lsbBits (bitsVal bs) bs.length = bs
  | [] => rfl
  | b :: bs => by
    have h2 : (b.toNat + 2 * bitsVal bs) / 2 = bitsVal bs := by cases b <;> simp <;> omega
    simp only [List.length_cons, lsbBits, bitsVal, h2, lsbBits_bitsVal bs]
    cases b <;> simp

/-- The value of a code written most significant bit first, one more bit at a time. -/
theorem msbBits_succ (i : Nat) : ∀ c, bitsVal (msbBits c (i + 1)) = 2 * bitsVal (msbBits c i) + c / 2 ^ i % 2 := by
  induction i with
  | zero =>
    intro c
    simp only [msbBits, List.nil_append, bitsVal, Nat.pow_zero, Nat.div_one]
    rcases Nat.mod_two_eq_zero_or_one c with h | h <;> simp [h]
  | succ i ih =>
    intro c
    rw [show msbBits c (i + 1 + 1) = msbBits (c / 2) (i + 1) ++ [c % 2 == 1] from rfl,
      show msbBits c (i + 1) = msbBits (c / 2) i ++ [c % 2 == 1] from rfl, bitsVal_append, bitsVal_append,
      ih (c / 2), msbBits_length, msbBits_length, Nat.div_div_eq_div_mul, ← Nat.pow_succ', Nat.pow_succ,
      Nat.mul_comm (2 ^ i) 2, Nat.mul_assoc]
    omega

theorem bitsVal_split (bs : List Bool) (m : Nat) (hm : m ≤ bs.length) :
    bitsVal bs = bitsVal (bs.take m) + 2 ^ m * bitsVal (bs.drop m) := by
  conv => lhs; rw [← List.take_append_drop m bs]
  rw [bitsVal_append, List.length_take, Nat.min_eq_left hm]

theorem bitsVal_take (bs : List Bool) (m : Nat) (hm : m ≤ bs.length) :
    bitsVal (bs.take m) = bitsVal bs % 2 ^ m := by
  have := bitsVal_lt (bs.take m)
  rw [List.length_take, Nat.min_eq_left hm] at this
  rw [bitsVal_split bs m hm, Nat.add_mul_mod_self_left, Nat.mod_eq_of_lt this]

theorem bitsVal_drop (bs : List Bool) (m : Nat) (hm : m ≤ bs.length) :
    bitsVal (bs.drop m) = bitsVal bs / 2 ^ m := by
  have := bitsVal_lt (bs.take m)
  rw [List.length_take, Nat.min_eq_left hm] at this
  rw [bitsVal_split bs m hm, Nat.add_mul_div_left _ _ (Nat.two_pow_pos m), Nat.div_eq_of_lt this, Nat.zero_add]

/-- Byte `k` of `bs` packed is bits `8 k` to `8 k + 8` of its value. -/
theorem packBits_get_val (bs : List Bool) (k : Nat) (hk : k < (packBits bs).size) (h8 : 8 * k + 8 ≤ bs.length) :
    (packBits bs)[k] = UInt8.ofNat (bitsVal bs / 2 ^ (8 * k) % 2 ^ 8) := by
  rw [packBits_getElem, bitsVal_take _ 8 (by simp; omega), bitsVal_drop _ _ (by omega)]

/-- The first word of `r`, packed, is `push_le`'s four bytes of its value. -/
theorem packBits_word (r : List Bool) (hr : 32 ≤ r.length) :
    packBits (r.take 32) = leBytes (bitsVal r % 2 ^ 32) 4 := by
  have hl : (r.take 32).length = 32 := by simp; omega
  apply ByteArray.ext_getElem (by rw [packBits_size, leBytes_size, hl])
  intro k hk hk'
  have hk4 : k < 4 := by rw [packBits_size, hl] at hk; omega
  rw [packBits_get_val _ _ hk (by omega), bitsVal_take _ _ hr]
  simp only [leBytes, leByte, ByteArray.getElem_eq_getElem_data, List.getElem_toArray, List.getElem_map,
    List.getElem_range, Nat.toUInt8_eq, Nat.pow_mul]

/-- Bits short of a byte, packed, are one byte of their value. -/
theorem packBits_one (y : List Bool) (h0 : 0 < y.length) (h8 : y.length ≤ 8) :
    packBits y = ⟨#[UInt8.ofNat (bitsVal y)]⟩ := by
  apply ByteArray.ext_getElem (by rw [packBits_size, one_size]; omega)
  intro k hk _
  rw [packBits_size] at hk
  obtain rfl : k = 0 := by omega
  rw [packBits_getElem, List.drop_zero, List.take_of_length_le (by omega), Nat.toUInt8_eq]
  rfl

/-! ## `bi_reverse` -/

theorem u32_or_bit (r b : Nat) (hb : b < 2) (hr : 2 * r + b < 2 ^ 32) :
    UInt32.ofNat (2 * r) ||| UInt32.ofNat b = UInt32.ofNat (2 * r + b) := by
  apply UInt32.toNat_inj.mp
  rw [UInt32.toNat_or, UInt32.toNat_ofNat', UInt32.toNat_ofNat', UInt32.toNat_ofNat',
    Nat.mod_eq_of_lt (by omega : 2 * r < 2 ^ 32), Nat.mod_eq_of_lt (by omega : b < 2 ^ 32), Nat.mod_eq_of_lt hr]
  have := Nat.two_pow_add_eq_or_of_lt (show b < 2 ^ 1 by omega) r
  simp only [Nat.pow_one] at this
  omega

/-- `bi_reverse code n` written as `n` bits least significant first is `code`'s
low `n` bits most significant first, as a Huffman code is packed. -/
theorem bi_reverse_ok (F : Nat) (hF : 32 < F) (c n : Nat) (hc : c < 2 ^ 32) (hn1 : 1 ≤ n) (hn : n ≤ 32) :
    Yields F («core:zlib/bi_reverse» (UInt32.ofNat c) (Int32.ofNat n)) (UInt32.ofNat (bitsVal (msbBits c n))) := by
  have hlt : ∀ i, bitsVal (msbBits c i) < 2 ^ i := fun i => by
    simpa only [msbBits_length] using bitsVal_lt (msbBits c i)
  have hp : ∀ i j, i ≤ j → 2 ^ i ≤ 2 ^ j := fun i j h => Nat.pow_le_pow_right (by omega) h
  rw [«core:zlib/bi_reverse»]
  refine Yields.bind (loop_exits _ _
    (fun i => (UInt32.ofNat (2 * bitsVal (msbBits c i)), UInt32.ofNat (c / 2 ^ i), Int32.ofNat (n - i)))
    (n - 1) F (UInt32.ofNat (bitsVal (msbBits c n)), UInt32.ofNat (c / 2 ^ n), Int32.ofNat 0)
    (by simp [bitsVal, msbBits]) (by omega) ?_ ?_) (Yields.pure F _ _)
  · intro i hi
    have hb := Nat.mod_lt (c / 2 ^ i) (show 0 < 2 by omega)
    have h1 := hlt (i + 1)
    have h2 := hp (i + 1) 32 (by omega)
    have hd : c / 2 ^ i < 2 ^ 32 := Nat.lt_of_le_of_lt (Nat.div_le_self _ _) hc
    rw [msbBits_succ] at h1
    simp only [u32_lit, i32_lit, u32_and_one,
      u32_or_bit (bitsVal (msbBits c i)) (c / 2 ^ i % 2) hb (by omega),
      u32_shr _ 1 hd (by omega), i32_sub (n - i) 1 (by omega), i32_le (n - i - 1) 0 (by omega) (by omega),
      u32_shl _ 1 (by omega), Nat.div_div_eq_div_mul, ← Nat.pow_succ, Nat.succ_eq_add_one, Nat.pow_one]
    simp only [show ¬ n - i - 1 ≤ 0 by omega, decide_false, ↓reduceIte, Bool.false_eq_true]
    refine Yields.pure_of_eq ?_
    rw [msbBits_succ, show n - (i + 1) = n - i - 1 by omega, Nat.mul_comm _ 2]
  · have hb := Nat.mod_lt (c / 2 ^ (n - 1)) (show 0 < 2 by omega)
    have h1 := hlt n
    have hd : c / 2 ^ (n - 1) < 2 ^ 32 := Nat.lt_of_le_of_lt (Nat.div_le_self _ _) hc
    have h2 := hp n 32 hn
    obtain ⟨m, rfl⟩ : ∃ m, n = m + 1 := ⟨n - 1, by omega⟩
    rw [msbBits_succ] at h1
    simp only [Nat.add_sub_cancel] at hb hd ⊢
    simp only [u32_lit, i32_lit, u32_and_one,
      u32_or_bit (bitsVal (msbBits c m)) (c / 2 ^ m % 2) hb (by omega),
      u32_shr _ 1 hd (by omega), i32_sub (m + 1 - m) 1 (by omega), i32_le (m + 1 - m - 1) 0 (by omega) (by omega),
      Nat.div_div_eq_div_mul, ← Nat.pow_succ, Nat.succ_eq_add_one, Nat.pow_one]
    simp only [show m + 1 - m - 1 = 0 by omega, Nat.le_refl, decide_true, ↓reduceIte, msbBits_succ]
    exact Yields.pure F _ _

/-! ## `BitWriter` -/

abbrev BW := «core:zlib/BitWriter»

/-- `w` holds the bits `bs`: whole bytes in its output, packed as `packBits`
packs them, and the fewer than 32 bits after them in `buf`. -/
def Holds (w : BW) (bs : List Bool) : Prop :=
  ∃ full rest, bs = full ++ rest ∧ full.length % 8 = 0 ∧ rest.length < 32 ∧
    w.bits = Int32.ofNat rest.length ∧ w.buf = UInt64.ofNat (bitsVal rest) ∧ Filled w.output (packBits full)

theorem write_bits_ok (F : Nat) (hF : 4 < F) (w : BW) (bs : List Bool) (h : Holds w bs) (v count : Nat)
    (hv : v < 2 ^ count) (hc : count ≤ 32) (hs : bs.length + count < 2 ^ 30) :
    ∃ w', Yields F («core:zlib/core:zlib/BitWriter::write_bits» w (UInt32.ofNat v) (Int32.ofNat count)) ((), w') ∧
      Holds w' (bs ++ lsbBits v count) := by
  obtain ⟨full, rest, rfl, ha, hr, hbits, hbuf, hout⟩ := h
  obtain ⟨out, buf, bits⟩ := w
  simp only at hbits hbuf hout
  subst hbits hbuf
  have hl : (rest ++ lsbBits v count).length = rest.length + count := by simp [lsbBits_length]
  have hval : bitsVal (rest ++ lsbBits v count) = v * 2 ^ rest.length + bitsVal rest := by
    rw [bitsVal_append, bitsVal_lsbBits, Nat.mod_eq_of_lt hv, Nat.mul_comm]; omega
  have hX : bitsVal (rest ++ lsbBits v count) < 2 ^ 64 := by
    have := bitsVal_lt (rest ++ lsbBits v count)
    rw [hl] at this
    exact Nat.lt_of_lt_of_le this (Nat.pow_le_pow_right (by omega) (by omega))
  have hor : UInt64.ofNat (bitsVal rest) ||| (Wado.cast (UInt32.ofNat v) : UInt64) <<<
      (Wado.cast (Int32.ofNat rest.length) : UInt64) = UInt64.ofNat (bitsVal (rest ++ lsbBits v count)) := by
    have hv32 : v < 2 ^ 32 := Nat.lt_of_lt_of_le hv (Nat.pow_le_pow_right (by omega) hc)
    rw [cast_u32_u64 v hv32, cast_i32_u64 _ (by omega), hval]
    exact u64_or_shl _ _ _ (bitsVal_lt rest) (by omega) (by omega)
  have hfull : (packBits full).size + 4 < 2 ^ 28 := by
    rw [packBits_size]; simp only [List.length_append] at hs; omega
  generalize hr' : rest ++ lsbBits v count = r' at hl hX hor
  have hbs : full ++ rest ++ lsbBits v count = full ++ r' := by rw [List.append_assoc, hr']
  rw [hbs]
  by_cases hlt : rest.length + count < 32
  · refine ⟨⟨out, UInt64.ofNat (bitsVal r'), Int32.ofNat (rest.length + count)⟩, ?_,
      full, r', rfl, ha, by omega, by rw [hl], rfl, hout⟩
    rw [«core:zlib/core:zlib/BitWriter::write_bits»]
    simp only [hor, i32_add]
    refine Yields.bind (loop_yields _ _ (fun _ => ⟨out, UInt64.ofNat (bitsVal r'), Int32.ofNat (rest.length + count)⟩)
      0 F rfl (by omega) (fun i hi => by omega) ?_) (Yields.pure F _ _)
    wado_step
    exact Yields.pure F _ _
  · obtain ⟨l', yl, hl'⟩ := push_le32_ok F hF out (packBits full) (UInt32.ofNat (bitsVal r')) hout hfull
    refine ⟨⟨l', UInt64.ofNat (bitsVal r' / 2 ^ 32), Int32.ofNat (rest.length + count - 32)⟩, ?_,
      full ++ r'.take 32, r'.drop 32, by rw [List.append_assoc, List.take_append_drop], ?_, ?_, ?_, ?_, ?_⟩
    · rw [«core:zlib/core:zlib/BitWriter::write_bits»]
      simp only [hor, i32_add]
      refine Yields.bind (loop_yields _ _
        (fun i => if i = 0 then ⟨out, UInt64.ofNat (bitsVal r'), Int32.ofNat (rest.length + count)⟩
          else ⟨l', UInt64.ofNat (bitsVal r' / 2 ^ 32), Int32.ofNat (rest.length + count - 32)⟩)
        1 F rfl (by omega) (fun i hi => ?_) ?_) (Yields.pure F _ _)
      · obtain rfl : i = 0 := by omega
        wado_step [cast_u64_u32]
        refine Yields.bind yl (Yields.pure_of_eq ?_)
        simp only [u64_shr _ 32 hX (by omega)]
      · wado_step
        exact Yields.pure F _ _
    · simp only [List.length_append, List.length_take]; omega
    · simp only [List.length_drop]; omega
    · simp only [List.length_drop, hl]
    · simp only [bitsVal_drop r' 32 (by omega)]
    · simp only
      rw [packBits_append _ _ ha, packBits_word r' (by omega)]
      rw [UInt32.toNat_ofNat'] at hl'
      exact hl'

/-- `loop_yields` for locals a pass leaves only described: pass `i` takes
locals `I i` holds of to some `I (i + 1)` holds of. -/
theorem loop_yields_ex {H : Mem → Prop} (body : σ → M (Step σ)) (I : Nat → σ → Prop) (k F : Nat) (hF : k < F)
    (hnext : ∀ i s, i < k → I i s → ∃ s', I (i + 1) s' ∧ Yields F (body s) (.next s') H)
    (hdone : ∀ s, I k s → Yields F (body s) (.done 0 s) H) (s : σ) (hs : I 0 s) :
    ∃ z, I k z ∧ Yields F (Wado.loop s body) (0, z) H := by
  have : ∀ G j s, k - j < G → j ≤ k → I j s → ∃ z, I k z ∧ Yields F (loopN body G s) (0, z) H := by
    intro G
    induction G with
    | zero => intro j s h; omega
    | succ G ih =>
      intro j s hG hj hi
      by_cases hjk : j = k
      · subst hjk
        refine ⟨s, hi, fun mem hm => ?_⟩
        simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind]
        rw [hdone s hi mem hm]; rfl
      · obtain ⟨s', hi', hy⟩ := hnext j s (by omega) hi
        obtain ⟨z, hz, hl⟩ := ih (j + 1) s' (by omega) (by omega) hi'
        refine ⟨z, hz, fun mem hm => ?_⟩
        simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind]
        rw [hy mem hm]
        exact hl mem hm
  obtain ⟨z, hz, hl⟩ := this F 0 s (by omega) (Nat.zero_le _) hs
  exact ⟨z, hz, fun mem hm => hl mem hm⟩

/-- `loop_yields_ex` with what runs after the loop, so that `refine` takes the
loop body from the goal. -/
theorem loop_bind_ex {H : Mem → Prop} (s : σ) (body : σ → M (Step σ)) (f : Nat × σ → M β) (I : Nat → σ → Prop)
    (k F : Nat) (hF : k < F)
    (hnext : ∀ i s, i < k → I i s → ∃ s', I (i + 1) s' ∧ Yields F (body s) (.next s') H)
    (hdone : ∀ s, I k s → Yields F (body s) (.done 0 s) H) (hs : I 0 s) (P : β → Prop)
    (hk : ∀ z, I k z → ∃ b, P b ∧ Yields F (f (0, z)) b H) :
    ∃ b, P b ∧ Yields F (Wado.loop s body >>= f) b H := by
  obtain ⟨z, hz, hy⟩ := loop_yields_ex body I k F hF hnext hdone s hs
  obtain ⟨b, hb, hf⟩ := hk z hz
  exact ⟨b, hb, Yields.bind hy hf⟩

theorem u64_and_255 (x : Nat) (h : x < 2 ^ 64) : UInt64.ofNat x &&& UInt64.ofNat 255 = UInt64.ofNat (x % 256) := by
  apply UInt64.toNat_inj.mp
  rw [UInt64.toNat_and, UInt64.toNat_ofNat', UInt64.toNat_ofNat', UInt64.toNat_ofNat', Nat.mod_eq_of_lt h,
    show 255 % 2 ^ 64 = 2 ^ 8 - 1 by decide, Nat.and_two_pow_sub_one_eq_mod]
  omega

theorem cast_u64_u8 (n : Nat) : (Wado.cast (UInt64.ofNat n) : UInt8) = UInt8.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt8.ofInt, UInt64.toNat_ofNat']
  apply UInt8.toNat_inj.mp
  simp
  omega

/-- What `flush`'s loop leaves after `i` passes over `rest`, the bits after the
whole bytes `full`. -/
def Flushed (full rest : List Bool) (i : Nat) (s : BW) : Prop :=
  s.bits = Int32.ofNat (rest.length - 8 * i) ∧ s.buf = UInt64.ofNat (bitsVal rest / 2 ^ (8 * i)) ∧
    Filled s.output (packBits (full ++ rest.take (8 * i)))

/-- `flush` writes the bits a writer holds, the last byte padded with zero bits,
and leaves it empty. -/
theorem flush_ok (F : Nat) (hF : 4 < F) (w : BW) (bs : List Bool) (h : Holds w bs) (hs : bs.length < 2 ^ 30) :
    ∃ w', Yields F («core:zlib/core:zlib/BitWriter::flush» w) ((), w') ∧
      w'.bits = Int32.ofNat 0 ∧ w'.buf = UInt64.ofNat 0 ∧ Filled w'.output (packBits bs) := by
  obtain ⟨full, rest, rfl, ha, hr, hbits, hbuf, hout⟩ := h
  have hB : bitsVal rest < 2 ^ 64 :=
    Nat.lt_of_lt_of_le (bitsVal_lt rest) (Nat.pow_le_pow_right (by omega) (by omega))
  have hfs : ∀ i, (packBits (full ++ rest.take (8 * i))).size < 2 ^ 28 := by
    intro i
    rw [packBits_size]
    simp only [List.length_append, List.length_take] at hs ⊢
    omega
  have hk : rest.length - 8 * (rest.length / 8) = rest.length % 8 := by omega
  have hBk : bitsVal rest / 2 ^ (8 * (rest.length / 8)) = bitsVal (rest.drop (8 * (rest.length / 8))) :=
    (bitsVal_drop _ _ (by omega)).symm
  have hd : (rest.drop (8 * (rest.length / 8))).length = rest.length % 8 := by simp; omega
  have hv : bitsVal rest / 2 ^ (8 * (rest.length / 8)) < 2 ^ (rest.length % 8) := by
    rw [hBk, ← hd]; exact bitsVal_lt _
  have h8 : bitsVal rest / 2 ^ (8 * (rest.length / 8)) < 256 := by
    have := Nat.lt_of_lt_of_le hv (Nat.pow_le_pow_right (show 0 < 2 by omega) (show rest.length % 8 ≤ 8 by omega))
    simpa using this
  obtain ⟨⟨u, w'⟩, ⟨hzb, hzu, hzo⟩, hy⟩ : ∃ b : Unit × BW, (b.2.bits = Int32.ofNat 0 ∧ b.2.buf = UInt64.ofNat 0 ∧
      Filled b.2.output (packBits (full ++ rest))) ∧ Yields F («core:zlib/core:zlib/BitWriter::flush» w) b := by
    rw [«core:zlib/core:zlib/BitWriter::flush»]
    refine loop_bind_ex _ _ _ (Flushed full rest) (rest.length / 8) F (by omega) ?_ ?_
      ⟨by simp [hbits], by simp [hbuf], by simpa using hout⟩ _ ?_
    · intro i s hi ⟨hsb, hsu, hso⟩
      obtain ⟨l', yl, hl'⟩ := push_ok s.output _ (UInt8.ofNat (bitsVal rest / 2 ^ (8 * i) % 256)) hso (hfs i)
      refine ⟨⟨l', UInt64.ofNat (bitsVal rest / 2 ^ (8 * (i + 1))), Int32.ofNat (rest.length - 8 * (i + 1))⟩,
        ⟨rfl, rfl, ?_⟩, ?_⟩
      · have ht : rest.take (8 * (i + 1)) = rest.take (8 * i) ++ (rest.drop (8 * i)).take 8 := by
          rw [Nat.mul_succ, List.take_add]
        have hl8 : ((rest.drop (8 * i)).take 8).length = 8 := by simp; omega
        simp only
        rw [ht, ← List.append_assoc, packBits_append _ _ (by simp only [List.length_append, List.length_take]; omega),
          packBits_one ((rest.drop (8 * i)).take 8) (by omega) (by omega),
          bitsVal_take _ _ (by simp; omega), bitsVal_drop _ _ (by omega)]
        exact hl'
      · obtain ⟨o, b, t⟩ := s
        simp only at hsb hsu yl
        subst hsb hsu
        wado_step [u64_and_255 _ (Nat.lt_of_le_of_lt (Nat.div_le_self _ _) hB), cast_u64_u8, yl]
        refine Yields.pure_of_eq ?_
        rw [u64_shr _ 8 (Nat.lt_of_le_of_lt (Nat.div_le_self _ _) hB) (by omega), Nat.div_div_eq_div_mul,
          ← Nat.pow_add, show 8 * i + 8 = 8 * (i + 1) by omega, show rest.length - 8 * i - 8 = rest.length - 8 * (i + 1)
            by omega]
    · intro s ⟨hsb, _, _⟩
      obtain ⟨o, b, t⟩ := s
      simp only at hsb
      subst hsb
      wado_step
      exact Yields.pure F _ _
    · intro z ⟨hzb, hzu, hzo⟩
      obtain ⟨o, b, t⟩ := z
      simp only at hzb hzu hzo
      subst hzb hzu
      by_cases h0 : rest.length % 8 = 0
      · refine ⟨((), ⟨o, UInt64.ofNat (bitsVal rest / 2 ^ (8 * (rest.length / 8))), Int32.ofNat 0⟩),
          ⟨rfl, ?_, ?_⟩, ?_⟩
        · have : bitsVal rest / 2 ^ (8 * (rest.length / 8)) = 0 := by rw [h0, Nat.pow_zero] at hv; omega
          simp only [this]
        · rw [List.take_of_length_le (by omega)] at hzo
          exact hzo
        · simp only [hk, h0]
          wado_step
          exact Yields.pure F _ _
      · obtain ⟨l', yl, hl'⟩ := push_ok o _ (UInt8.ofNat (bitsVal rest / 2 ^ (8 * (rest.length / 8)))) hzo (hfs _)
        refine ⟨((), ⟨l', UInt64.ofNat 0, Int32.ofNat 0⟩), ⟨rfl, rfl, ?_⟩, ?_⟩
        · simp only
          rw [← List.take_append_drop (8 * (rest.length / 8)) rest, ← List.append_assoc,
            packBits_append _ _ (by simp only [List.length_append, List.length_take]; omega),
            packBits_one (rest.drop (8 * (rest.length / 8))) (by omega) (by omega), ← hBk]
          exact hl'
        · simp only [hk]
          wado_step [u64_and_255 _ (Nat.lt_of_le_of_lt (Nat.div_le_self _ _) hB), cast_u64_u8,
            Nat.mod_eq_of_lt h8, yl]
          exact Yields.pure F _ _
  exact ⟨w', hy, hzb, hzu, hzo⟩

/-- After `flush`, the writer holds the bits padded to a whole byte, as
`align_runs` skips them. -/
theorem flush_holds (F : Nat) (hF : 4 < F) (w : BW) (bs : List Bool) (h : Holds w bs) (hs : bs.length < 2 ^ 30) :
    ∃ w', Yields F («core:zlib/core:zlib/BitWriter::flush» w) ((), w') ∧ Holds w' (bs ++ padBits bs.length) := by
  obtain ⟨w', hy, hb, hu, ho⟩ := flush_ok F hF w bs h hs
  refine ⟨w', hy, bs ++ padBits bs.length, [], by simp, ?_, by simp, by simpa using hb, by simpa [bitsVal] using hu,
    ?_⟩
  · simp only [padBits, List.length_append, List.length_replicate]; omega
  · rw [padBits, packBits_pad _ _ (by omega)]; exact ho

theorem new_ok (F : Nat) : ∃ w, Yields F «core:zlib/core:zlib/BitWriter::new» w ∧ Holds w [] := by
  refine ⟨⟨⟨#[], Int32.ofNat 0⟩, UInt64.ofNat 0, Int32.ofNat 0⟩, ?_, [], [], rfl, rfl, by simp, rfl, rfl,
    ⟨⟨rfl, fun k hk => by simp [packBits_size] at hk, by simp [packBits_size], by simp [packBits_size]⟩, by simp⟩⟩
  rw [«core:zlib/core:zlib/BitWriter::new»]
  wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2514>>::from»,
    Builtin.array_len]
  exact Yields.pure F _ _

/-- A packed encoding entry: the bit-reversed code in the low 16 bits, its
length in the 8 above, as `enc_pack` builds it. -/
theorem write_code_ok (F : Nat) (hF : 4 < F) (w : BW) (bs : List Bool) (h : Holds w bs) (v len : Nat)
    (hv : v < 2 ^ len) (hl : len ≤ 16) (hs : bs.length + len < 2 ^ 30) :
    ∃ w', Yields F («core:zlib/core:zlib/BitWriter::write_code» w (Int32.ofNat (v + 65536 * len))) ((), w') ∧
      Holds w' (bs ++ lsbBits v len) := by
  have hv16 : v < 65536 := Nat.lt_of_lt_of_le hv (Nat.pow_le_pow_right (n := 2) (by omega) hl)
  obtain ⟨w', hy, hw⟩ := write_bits_ok F hF w bs h v len hv (by omega) hs
  refine ⟨w', ?_, hw⟩
  have hlow : Int32.ofNat (v + 65536 * len) &&& Int32.ofNat 65535 = Int32.ofNat v := by
    rw [show (65535 : Nat) = 2 ^ 16 - 1 from rfl, i32_and_low _ 16 (by omega)]; congr 1; omega
  have hlen : («core:zlib/enc_len» (Int32.ofNat (v + 65536 * len)) : M Int32) = pure (Int32.ofNat len) := by
    have h255 := i32_and_low ((v + 65536 * len) / 2 ^ 16) 8 (by omega)
    simp only [Nat.reducePow, Nat.reduceSub] at h255
    rw [«core:zlib/enc_len», i32_lit, i32_lit, i32_shr _ 16 (by omega) (by omega)]
    simp only [Nat.reducePow, h255]
    congr 2; omega
  rw [«core:zlib/core:zlib/BitWriter::write_code»]
  wado_step [hlow, hlen, cast_i32_u32 v (by omega)]
  exact Yields.bind hy (Yields.pure F _ _)

/-- `bi_reverse`'s value, written least significant bit first, is the code
most significant bit first. -/
theorem lsbBits_msbBits (c n : Nat) : lsbBits (bitsVal (msbBits c n)) n = msbBits c n := by
  have := lsbBits_bitsVal (msbBits c n)
  rwa [msbBits_length] at this

/-- info: 'TranslatedBitWriter.bi_reverse_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms bi_reverse_ok
/-- info: 'TranslatedBitWriter.write_bits_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms write_bits_ok
/-- info: 'TranslatedBitWriter.write_code_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms write_code_ok
/-- info: 'TranslatedBitWriter.flush_holds' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms flush_holds
/-- info: 'TranslatedBitWriter.new_ok' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms new_ok

end TranslatedBitWriter
