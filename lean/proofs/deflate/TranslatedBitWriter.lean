import TranslatedGzipWrite
import Zlib.ContainerWrite

/-!
# `BitWriter` and `bi_reverse`, as `wado lean` translates them, write the spec's bits
-/

open Wado Translated Zlib Encode BlockWrite ContainerWrite TranslatedStep TranslatedGzipWrite

namespace TranslatedBitWriter

/-- The first word of `r`, packed, is `push_le`'s four bytes of its value. -/
theorem packBits_word (r : List Bool) (hr : 32 ≤ r.length) :
    packBits (r.take 32) = leBytes (bitsVal r % 2 ^ 32) 4 := by
  have hl : (r.take 32).length = 32 := by simp; omega
  apply ByteArray.ext_getElem (by rw [packBits_size, leBytes_size, hl])
  intro k hk hk'
  have hk4 : k < 4 := by rw [packBits_size, hl] at hk; omega
  rw [packBits_get_val _ _ hk (by omega), bitsVal_take _ _ hr]
  simp only [leBytes, byteRun, leByte, ByteArray.getElem_eq_getElem_data, List.getElem_toArray, List.getElem_map,
    List.getElem_range, Nat.toUInt8_eq, Nat.pow_mul]

/-! ## `bi_reverse` -/

/-- `bi_reverse code n` written as `n` bits least significant first is `code`'s
low `n` bits most significant first, as a Huffman code is packed. -/
theorem bi_reverse_ok (F : Nat) (hF : 32 < F) (c n : Nat) (hc : c < 2 ^ 32) (hn1 : 1 ≤ n) (hn : n ≤ 32) :
    Yields F («core:zlib/bi_reverse» (UInt32.ofNat c) (Int32.ofNat n)) (UInt32.ofNat (bitsVal (msbBits c n))) := by
  have hlt : ∀ i, bitsVal (msbBits c i) < 2 ^ i := fun i => by
    simpa only [msbBits_length] using bitsVal_lt (msbBits c i)
  have hp : ∀ i j, i ≤ j → 2 ^ i ≤ 2 ^ j := fun i j h => Nat.pow_le_pow_right (by omega) h
  rw [«core:zlib/bi_reverse», «core:zlib/bi_reverse$loop_1».eq_unfold]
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
    (hv : v < 2 ^ count) (hc : count ≤ 32) (hs : bs.length + count < 2 ^ 31) :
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
  generalize hr' : rest ++ lsbBits v count = r' at hl hX hor
  have hbs : full ++ rest ++ lsbBits v count = full ++ r' := by rw [List.append_assoc, hr']
  rw [hbs]
  by_cases hlt : rest.length + count < 32
  · refine ⟨⟨out, UInt64.ofNat (bitsVal r'), Int32.ofNat (rest.length + count)⟩, ?_,
      full, r', rfl, ha, by omega, by rw [hl], rfl, hout⟩
    rw [«core:zlib/core:zlib/BitWriter::write_bits», «core:zlib/core:zlib/BitWriter::write_bits$loop_1».eq_unfold]
    simp only [hor, i32_add]
    refine Yields.bind (loop_yields _ _ (fun _ => ⟨out, UInt64.ofNat (bitsVal r'), Int32.ofNat (rest.length + count)⟩)
      0 F rfl (by omega) (fun i hi => by omega) ?_) (Yields.pure F _ _)
    wado_step
    exact Yields.pure F _ _
  · have hfull : (packBits full).size + 4 < 2 ^ 28 := by
      rw [packBits_size]; simp only [List.length_append] at hs; omega
    obtain ⟨l', yl, hl'⟩ := push_le32_ok F hF out (packBits full) (UInt32.ofNat (bitsVal r')) hout hfull
    refine ⟨⟨l', UInt64.ofNat (bitsVal r' / 2 ^ 32), Int32.ofNat (rest.length + count - 32)⟩, ?_,
      full ++ r'.take 32, r'.drop 32, by rw [List.append_assoc, List.take_append_drop], ?_, ?_, ?_, ?_, ?_⟩
    · rw [«core:zlib/core:zlib/BitWriter::write_bits», «core:zlib/core:zlib/BitWriter::write_bits$loop_1».eq_unfold]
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

/-- What `flush`'s loop leaves after `i` passes over `rest`, the bits after the
whole bytes `full`. -/
def Flushed (full rest : List Bool) (i : Nat) (s : BW) : Prop :=
  s.bits = Int32.ofNat (rest.length - 8 * i) ∧ s.buf = UInt64.ofNat (bitsVal rest / 2 ^ (8 * i)) ∧
    Filled s.output (packBits (full ++ rest.take (8 * i)))

/-- `flush` writes the bits a writer holds, the last byte padded with zero bits,
and leaves it empty. -/
theorem flush_ok (F : Nat) (hF : 4 < F) (w : BW) (bs : List Bool) (h : Holds w bs) (hs : bs.length < 2 ^ 31) :
    ∃ w', Yields F («core:zlib/core:zlib/BitWriter::flush» w) ((), w') ∧
      w'.bits = Int32.ofNat 0 ∧ w'.buf = UInt64.ofNat 0 ∧ Filled w'.output (packBits bs) := by
  obtain ⟨full, rest, rfl, ha, hr, hbits, hbuf, hout⟩ := h
  have hB : bitsVal rest < 2 ^ 64 :=
    Nat.lt_of_lt_of_le (bitsVal_lt rest) (Nat.pow_le_pow_right (by omega) (by omega))
  have hfs : ∀ i, i ≤ rest.length / 8 → (packBits (full ++ rest.take (8 * i))).size < 2 ^ 28 := by
    intro i hi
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
    rw [«core:zlib/core:zlib/BitWriter::flush», «core:zlib/core:zlib/BitWriter::flush$loop_1».eq_unfold]
    refine loop_bind_ex _ _ _ (Flushed full rest) (rest.length / 8) F (by omega) ?_ ?_
      ⟨by simp [hbits], by simp [hbuf], by simpa using hout⟩ _ ?_
    · intro i s hi ⟨hsb, hsu, hso⟩
      obtain ⟨l', yl, hl'⟩ :=
        push_ok s.output _ (UInt8.ofNat (bitsVal rest / 2 ^ (8 * i) % 256)) hso (hfs i (by omega))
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
      · obtain ⟨l', yl, hl'⟩ :=
          push_ok o _ (UInt8.ofNat (bitsVal rest / 2 ^ (8 * (rest.length / 8)))) hzo (hfs _ (by omega))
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
theorem flush_holds (F : Nat) (hF : 4 < F) (w : BW) (bs : List Bool) (h : Holds w bs) (hs : bs.length < 2 ^ 31) :
    ∃ w', Yields F («core:zlib/core:zlib/BitWriter::flush» w) ((), w') ∧ Holds w' (bs ++ padBits bs.length) := by
  obtain ⟨w', hy, hb, hu, ho⟩ := flush_ok F hF w bs h hs
  refine ⟨w', hy, bs ++ padBits bs.length, [], by simp, ?_, by simp, by simpa using hb, by simpa [bitsVal] using hu,
    ?_⟩
  · simp only [padBits, List.length_append, List.length_replicate]; omega
  · rw [padBits, packBits_pad _ _ (by omega)]; exact ho

theorem new_ok (F : Nat) : ∃ w, Yields F «core:zlib/core:zlib/BitWriter::new» w ∧ Holds w [] := by
  refine ⟨⟨⟨#[], Int32.ofNat 0⟩, UInt64.ofNat 0, Int32.ofNat 0⟩, ?_, [], [], rfl, rfl, by simp, rfl, rfl,
    ⟨⟨⟨rfl, by simp [packBits_size], fun k hk => by simp [packBits_size] at hk⟩, by simp [packBits_size]⟩, by simp⟩⟩
  rw [«core:zlib/core:zlib/BitWriter::new»]
  wado_step [«core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2503>>::from»,
    Builtin.array_len]
  exact Yields.pure F _ _

/-- A packed encoding entry: the bit-reversed code in the low 16 bits, its
length in the 8 above, as `enc_pack_ok` states `enc_pack` builds it. -/
theorem write_code_ok (F : Nat) (hF : 4 < F) (w : BW) (bs : List Bool) (h : Holds w bs) (v len : Nat)
    (hv : v < 2 ^ len) (hl : len ≤ 16) (hs : bs.length + len < 2 ^ 31) :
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

/-- `enc_pack` of a code and its length is the entry `write_code_ok` takes. -/
theorem enc_pack_ok (F : Nat) (v len : Nat) (hv : v < 65536) (hl : len < 256) :
    Yields F («core:zlib/enc_pack» (Int32.ofNat v) (Int32.ofNat len)) (Int32.ofNat (v + 65536 * len)) := by
  have hlow := i32_and_low v 16 (by omega)
  have h255 := i32_and_low len 8 (by omega)
  simp only [Nat.reducePow, Nat.reduceSub, Nat.mod_eq_of_lt hv, Nat.mod_eq_of_lt hl] at hlow h255
  rw [«core:zlib/enc_pack»]
  simp only [i32_lit, hlow, h255, TranslatedInflateTableRun.i32_shl len 16 (by omega),
    TranslatedInflateTableRun.i32_or_add v len 16 (by omega), Nat.reducePow]
  exact Yields.pure_of_eq (by congr 2; omega)

/-- A Huffman code as `gen_huffman_codes` stores it, `enc_pack` of
`bi_reverse`, then written by `write_code`: the code's bits most significant
first. -/
theorem write_huffman_ok (F : Nat) (hF : 32 < F) (w : BW) (bs : List Bool) (h : Holds w bs) (c len : Nat)
    (hc : c < 2 ^ 32) (h1 : 1 ≤ len) (hl : len ≤ 16) (hs : bs.length + len < 2 ^ 31) :
    ∃ e w', Yields F (do
        let r ← «core:zlib/bi_reverse» (UInt32.ofNat c) (Int32.ofNat len)
        «core:zlib/enc_pack» (Wado.cast r : Int32) (Int32.ofNat len)) e ∧
      Yields F («core:zlib/core:zlib/BitWriter::write_code» w e) ((), w') ∧ Holds w' (bs ++ msbBits c len) := by
  have hv : bitsVal (msbBits c len) < 2 ^ len := by simpa only [msbBits_length] using bitsVal_lt (msbBits c len)
  have hv16 : bitsVal (msbBits c len) < 65536 :=
    Nat.lt_of_lt_of_le hv (Nat.pow_le_pow_right (show 0 < 2 by omega) hl)
  obtain ⟨w', hy, hw⟩ := write_code_ok F (by omega) w bs h _ len hv hl hs
  rw [lsbBits_msbBits] at hw
  refine ⟨_, w', Yields.bind (bi_reverse_ok F hF c len hc h1 (by omega)) ?_, hy, hw⟩
  rw [cast_u32_i32]
  exact enc_pack_ok F _ len hv16 (by omega)

/-- info: 'TranslatedBitWriter.write_huffman_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms write_huffman_ok
/-- info: 'TranslatedBitWriter.flush_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms flush_ok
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
