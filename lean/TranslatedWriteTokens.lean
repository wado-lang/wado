import TranslatedCodeTables
import TranslatedBitWriter
import TranslatedTokens

open Wado Translated Zlib Canonical Encode BlockWrite TranslatedStep TranslatedMatcher TranslatedHuffmanTree
  TranslatedHuffmanBuild TranslatedHuffmanCodes TranslatedCodeTables TranslatedBitWriter

/-!
# `write_tokens` writes the bits of section 3.2.5 that `codes` reads back
-/

namespace TranslatedWriteTokens

/-- The high half of any `i32`, as `token_dist` takes it: the arithmetic shift
fills with ones a value past `2^31`, which the mask then drops. -/
theorem i32_hi16 (n : Nat) :
    (Int32.ofNat n >>> Int32.ofNat 16) &&& Int32.ofNat 65535 = Int32.ofNat (n / 65536 % 65536) := by
  apply Int32.toBitVec_inj.mp
  have hs : (Int32.ofNat 16).toBitVec.smod 32 = BitVec.ofNat 32 16 := by decide
  rw [Int32.toBitVec_and, Int32.toBitVec_shiftRight, hs,
    show (Int32.ofNat n).toBitVec = BitVec.ofNat 32 n from rfl,
    show (Int32.ofNat 65535).toBitVec = BitVec.ofNat 32 65535 from rfl,
    show (Int32.ofNat (n / 65536 % 65536)).toBitVec = BitVec.ofNat 32 (n / 65536 % 65536) from rfl]
  apply BitVec.eq_of_getLsbD_eq
  intro i hi
  simp only [BitVec.sshiftRight', BitVec.getLsbD_and, BitVec.getLsbD_sshiftRight, BitVec.getLsbD_ofNat]
  rw [show (65536 : Nat) = 2 ^ 16 from rfl, Nat.testBit_mod_two_pow, Nat.testBit_div_two_pow]
  by_cases h16 : i < 16
  · have : (65535 : Nat).testBit i = true := by revert i; decide
    simp [this, h16, show ¬ 32 ≤ i by omega, Nat.add_comm, show i + 16 < 32 by omega, hi]
  · have : (65535 : Nat).testBit i = false := by
      apply Nat.testBit_lt_two_pow
      exact Nat.lt_of_lt_of_le (by decide) (Nat.pow_le_pow_right (by decide) (by omega : 16 ≤ i))
    simp [this, h16]

/-- `token_sym` takes the low 16 bits of a packed token. -/
theorem sym_pack (n : Nat) : «core:zlib/token_sym» (Int32.ofNat n) = pure (Int32.ofNat (n % 65536)) := by
  simp only [«core:zlib/token_sym», i32_lit, show (65535 : Nat) = 2 ^ 16 - 1 from rfl, i32_and_low n 16 (by omega)]

/-- `token_dist` takes the high 16 bits of a packed token. -/
theorem dist_pack (n : Nat) : «core:zlib/token_dist» (Int32.ofNat n) = pure (Int32.ofNat (n / 65536 % 65536)) := by
  simp only [«core:zlib/token_dist», i32_lit, i32_hi16]

/-- Entry `k` of a list of packed tokens. -/
theorem tok_get (l : TranslatedTokens.Ints) (vs : List Nat) (h : TranslatedTokens.IntsHold l vs) (k : Nat)
    (hk : k < vs.length) :
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      l (Int32.ofNat k) = pure (Int32.ofNat vs[k]) := by
  have hs := h.cap
  have hz := h.size
  have hg := h.get k hk
  rw [getElem!_pos l.repr k (by omega)] at hg
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>::len», h.used, Builtin.array_get_value,
    Int32.toInt_ofNat_of_lt (show k < 2 ^ 31 by omega), Int.toNat_natCast, getElem?_pos l.repr k (by omega), hg,
    i32_lit, i32_le 0 k (by omega) (by omega), i32_lt k vs.length (by omega) (by omega), Nat.zero_le, hk,
    decide_true, Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind,
    i32_lt k 0 (by omega) (by omega), Nat.not_lt_zero]
  rfl

/-- Writing the tree entry of a symbol with a code writes its code. -/
theorem tree_code {β : Type} (tr : Ints) (L : Nat → Nat) (S s : Nat) (htr : IntsHold tr (treeCode L S) S)
    (hc : HasCode (lensArr L S) s) (w : BW) (bs : List Bool) (h : Holds w bs)
    (hs : (bs ++ codeBits (lensArr L S) s).length < 2 ^ 30)
    (F : Nat) (hF : 4 < F) (H : Mem → Prop) (k : Unit × BW → M β) (R : β → Prop)
    (hk : ∀ w', Holds w' (bs ++ codeBits (lensArr L S) s) → ∃ b, R b ∧ Yields F (k ((), w')) b H) :
    ∃ b, R b ∧ Yields F
      («core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
        tr (Int32.ofNat s) >>= fun c => «core:zlib/core:zlib/BitWriter::write_code» w c >>= k) b H := by
  obtain ⟨hsS, hl1, hl15⟩ := hc
  rw [lensArr_size] at hsS
  rw [lensArr_get L S s hsS] at hl1 hl15
  have hlen := msbBits_length (code (lensArr L S) s) (L s)
  rw [List.length_append, codeBits, lensArr_get L S s hsS, hlen] at hs
  have hv := bitsVal_lt (msbBits (code (lensArr L S) s) (L s))
  rw [hlen] at hv
  obtain ⟨w', hy, hw⟩ := write_code_ok F hF w bs h _ (L s) hv (by simp [maxBits] at hl15; omega)
    (by simp [maxBits] at hl15; omega)
  rw [lsbBits_msbBits] at hw
  obtain ⟨b, hb, hk'⟩ := hk w' (by rw [codeBits, lensArr_get L S s hsS]; exact hw)
  refine ⟨b, hb, ?_⟩
  simp only [ints_get tr _ S htr s hsS, pure_bind, treeCode, show ¬ L s = 0 by omega, ↓reduceIte]
  exact Yields.bind (hy.mono fun _ _ => trivial) hk'

/-- The extra bits of a row, written only where the row has some: its base
read from a global table, and the value's offset above it. -/
theorem extra_bits {β : Type} (g : Wado.M Ints) (rows : List Row) (n : Nat) (hn : n < 2 ^ 30)
    (hg : ∀ F H, Yields (F + 1) g (column rows n Row.low) H) (c : Nat) (hc : c < n) (op : Int32 → UInt32)
    (w : BW) (bs : List Bool) (h : Holds w bs) (v e : Nat) (hop : op (Int32.ofNat (rowAt rows c).low) = UInt32.ofNat v)
    (hv : v < 2 ^ e) (he : e ≤ 13) (hs : bs.length + e < 2 ^ 30) (F : Nat) (hF : 4 < F) (H : Mem → Prop)
    (K : Unit × BW → M β) (R : β → Prop)
    (hK : ∀ w', Holds w' (bs ++ lsbBits v e) → ∃ b, R b ∧ Yields F (K ((), w')) b H) :
    ∃ b, R b ∧ Yields F (if decide (Int32.ofNat e > Int32.ofNat 0) = true then
      (g >>= fun t =>
        «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
          t (Int32.ofNat c) >>= fun b =>
        «core:zlib/core:zlib/BitWriter::write_bits» w (op b) (Int32.ofNat e) >>= K)
      else K ((), w)) b H := by
  by_cases he0 : e = 0
  · subst he0
    simp only [show ¬ (Int32.ofNat 0 > Int32.ofNat 0) from by decide, decide_false, Bool.false_eq_true, ↓reduceIte]
    exact hK w (by simpa [lsbBits] using h)
  · simp only [gt_iff_lt, i32_lt 0 e (by omega) (by omega), show 0 < e by omega, decide_true,
      ↓reduceIte]
    refine global_bind g rows n Row.low hn hg c hc F (by omega) H _ R ?_
    obtain ⟨w', hy, hw⟩ := write_bits_ok F hF w bs h v e hv (by omega) (by omega)
    obtain ⟨b, hb, hk'⟩ := hK w' hw
    rw [hop]
    exact ⟨b, hb, Yields.bind (hy.mono fun _ _ => trivial) hk'⟩

theorem length_rows_facts : ∀ r ∈ lengthRows, 3 ≤ r.low ∧ r.extra ≤ 13 := by decide
theorem distance_rows_facts : ∀ r ∈ distanceRows, r.extra ≤ 13 := by decide

/-- `write_match` writes a match's bits (`tokenBits`). -/
theorem write_match_ok (w : BW) (bs : List Bool) (hw : Holds w bs) (lt dt : Ints) (LL DL : Nat → Nat)
    (SL SD W : Nat) (hlt : IntsHold lt (treeCode LL SL) SL) (hdt : IntsHold dt (treeCode DL SD) SD)
    (len dist : Nat) (hok : TokenOk (lensArr LL SL) (lensArr DL SD) W (.copy len dist))
    (hs : (bs ++ tokenBits (lensArr LL SL) (lensArr DL SD) (.copy len dist)).length < 2 ^ 30)
    (F : Nat) (hF : 4 < F) (H : Mem → Prop) :
    ∃ w', Yields F («core:zlib/write_match» w (Int32.ofNat len) (Int32.ofNat dist) lt dt ⟨lenTab, 256⟩
      ⟨distTab, 512⟩) ((), w') H ∧ Holds w' (bs ++ tokenBits (lensArr LL SL) (lensArr DL SD) (.copy len dist)) := by
  suffices hs' : ∃ r : Unit × BW, Holds r.2 (bs ++ tokenBits (lensArr LL SL) (lensArr DL SD) (.copy len dist)) ∧
      Yields F («core:zlib/write_match» w (Int32.ofNat len) (Int32.ofNat dist) lt dt ⟨lenTab, 256⟩
        ⟨distTab, 512⟩) r H by
    obtain ⟨⟨_, w'⟩, hr, hy⟩ := hs'
    exact ⟨w', hy, hr⟩
  obtain ⟨hl3, hl258, hd1, hd32, -, hcl, hcd⟩ := hok
  obtain ⟨hrl, hlow, hhigh, hfit⟩ := length_row len hl3 hl258
  obtain ⟨hrd, hdlow, hdhigh, hdfit⟩ := distance_row dist hd1 hd32
  have hlr := length_rows_facts _ (List.getElem_mem hrl)
  have hdr := distance_rows_facts _ (List.getElem_mem hrd)
  rw [← rowAt_eq _ _ hrl] at hlow hhigh hfit hlr
  rw [← rowAt_eq _ _ hrd] at hdlow hdhigh hdfit hdr
  have hrl29 : rowOf lengthRows len < 29 := hrl
  have hrd30 : rowOf distanceRows dist < 30 := hrd
  have hold : LensHold ⟨lenTab, Int32.ofNat 256⟩ lenL 256 := lenTab_hold
  have hlc := lenL_row len hl3 hl258
  have hll := lenL_lt (len - 3) (by omega)
  have htb : tokenBits (lensArr LL SL) (lensArr DL SD) (.copy len dist) =
      codeBits (lensArr LL SL) (257 + rowOf lengthRows len) ++
        (lsbBits (len - (rowAt lengthRows (rowOf lengthRows len)).low)
          (rowAt lengthRows (rowOf lengthRows len)).extra ++
        (codeBits (lensArr DL SD) (rowOf distanceRows dist) ++
          lsbBits (dist - (rowAt distanceRows (rowOf distanceRows dist)).low)
            (rowAt distanceRows (rowOf distanceRows dist)).extra)) := rfl
  rw [htb] at hs ⊢
  simp only [List.length_append, lsbBits_length] at hs
  simp only [«core:zlib/write_match», i32_lit, i32_sub len 3 (by omega)]
  refine bind_ex (lens_get _ _ 256 hold (len - 3) (by omega) F H) ?_
  simp only [TranslatedInflateCopy.cast_u8_i32, hlc, cast_lens (rowOf lengthRows len) (by omega), i32_add]
  refine tree_code lt LL SL _ hlt hcl w _ hw (by simp only [List.length_append]; omega) F hF H _ _
    fun w2 hw2 => ?_
  refine global_bind _ lengthRows 29 Row.extra (by decide) length_extra _ hrl29 F (by omega) H _ _ ?_
  refine extra_bits _ lengthRows 29 (by decide) length_base _ hrl29 _ w2 _ hw2 _
    (rowAt lengthRows (rowOf lengthRows len)).extra ?_ hfit hlr.2
    (by simp only [List.length_append]; omega) F hF H _ _ fun w3 hw3 => ?_
  · generalize (rowAt lengthRows (rowOf lengthRows len)).low = lo at hlow hlr
    simp only [i32_sub len lo hlow, cast_i32_u32 (len - lo) (by omega)]
  refine bind_ex (dist_code_ok dist F hd1 hd32 H) ?_
  refine tree_code dt DL SD _ hdt hcd w3 _ hw3 (by simp only [List.length_append, lsbBits_length]; omega) F
    hF H _ _ fun w4 hw4 => ?_
  refine global_bind _ distanceRows 30 Row.extra (by decide) dist_extra _ hrd30 F (by omega) H _ _ ?_
  refine extra_bits _ distanceRows 30 (by decide) dist_base _ hrd30 _ w4 _ hw4 _
    (rowAt distanceRows (rowOf distanceRows dist)).extra ?_ hdfit hdr
    (by simp only [List.length_append, lsbBits_length]; omega) F hF H _ _
    fun w5 hw5 => ⟨((), w5), ?_, Yields.pure _ _ _⟩
  · generalize (rowAt distanceRows (rowOf distanceRows dist)).low = lo at hdlow
    simp only [i32_sub dist lo hdlow, cast_i32_u32 (dist - lo) (by omega)]
  · simpa [List.append_assoc] using hw5

open TranslatedTokens (pack) in
/-- `write_tokens` writes the tokens' bits and the end-of-block code (`blockData`). -/
theorem write_tokens_ok (w : BW) (bs : List Bool) (hw : Holds w bs) (tl : TranslatedTokens.Ints)
    (ts : List Lz77.Token) (htl : TranslatedTokens.IntsHold tl (ts.map pack)) (lt dt : Ints)
    (LL DL : Nat → Nat) (SL SD W : Nat) (hlt : IntsHold lt (treeCode LL SL) SL)
    (hdt : IntsHold dt (treeCode DL SD) SD)
    (hok : ∀ t ∈ ts, TokenOk (lensArr LL SL) (lensArr DL SD) W t) (h256 : HasCode (lensArr LL SL) 256)
    (hbits : bs.length + (blockData (lensArr LL SL) (lensArr DL SD) ts).length < 2 ^ 30)
    (hn : ts.length < 2 ^ 28) (F : Nat) (hF : ts.length + 5 < F) (H : Mem → Prop) :
    ∃ w', Yields F («core:zlib/write_tokens» w tl (Int32.ofNat ts.length) lt dt ⟨lenTab, 256⟩ ⟨distTab, 512⟩)
      ((), w') H ∧ Holds w' (bs ++ blockData (lensArr LL SL) (lensArr DL SD) ts) := by
  let tb := tokenBits (lensArr LL SL) (lensArr DL SD)
  have hall : (bs ++ ts.flatMap tb).length + (codeBits (lensArr LL SL) 256).length < 2 ^ 30 := by
    simpa [blockData, tb, Nat.add_assoc] using hbits
  have hpre : ∀ k, (bs ++ (ts.take k).flatMap tb).length ≤ (bs ++ ts.flatMap tb).length := fun k => by
    conv => rhs; rw [← List.take_append_drop k ts]
    rw [List.flatMap_append, List.length_append, List.length_append, List.length_append]
    omega
  let I : BW × Int32 → Prop := fun s => ∃ i, s.2 = Int32.ofNat i ∧ i ≤ ts.length ∧
    Holds s.1 (bs ++ (ts.take i).flatMap tb)
  let μ : BW × Int32 → Nat := fun s => ts.length - s.2.toBitVec.toNat
  let Q : Nat × (BW × Int32) → Prop := fun r => Holds r.2.1 (bs ++ ts.flatMap tb)
  suffices hs : ∃ r : Unit × BW, Holds r.2 (bs ++ blockData (lensArr LL SL) (lensArr DL SD) ts) ∧
      Yields F («core:zlib/write_tokens» w tl (Int32.ofNat ts.length) lt dt ⟨lenTab, 256⟩ ⟨distTab, 512⟩) r H by
    obtain ⟨⟨_, w'⟩, hr, hy⟩ := hs
    exact ⟨w', hy, hr⟩
  simp only [«core:zlib/write_tokens»]
  refine loop_bind_measure (w, 0) _ _ I μ Q F ?_ ⟨0, rfl, Nat.zero_le _, by simpa using hw⟩
    (by show ts.length - (Int32.ofNat 0).toBitVec.toNat < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
  · rintro ⟨w1, i'⟩ ⟨i, hi', hi, hw1⟩
    simp only at hi'; subst hi'
    by_cases hin : i < ts.length
    · have hoki := hok ts[i] (List.getElem_mem hin)
      have htake : ts.take (i + 1) = ts.take i ++ [ts[i]] := List.take_succ_eq_append_getElem hin
      have hb1 := hpre (i + 1)
      rw [htake, List.flatMap_append, List.flatMap_singleton] at hb1
      have hmeas : ts.length - (Int32.ofNat (i + 1)).toBitVec.toNat < ts.length - (Int32.ofNat i).toBitVec.toNat := by
        rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
      simp only [i32_lt i ts.length (by omega) (by omega), hin, decide_true, Bool.not_true, Bool.false_eq_true,
        ↓reduceIte, tok_get tl _ htl i (by simp; omega), List.getElem_map, pure_bind, i32_lit, i32_add]
      simp only at hw1
      cases ht : ts[i] with
      | lit b =>
        rw [ht] at hoki hb1
        have hb := b.toNat_lt
        simp only [TranslatedTokens.pack, sym_pack, Nat.mod_eq_of_lt (show b.toNat < 65536 by omega), pure_bind,
          i32_lt b.toNat 256 (by omega) (by omega), hb, decide_true, ↓reduceIte]
        have hcb : tb (.lit b) = codeBits (lensArr LL SL) b.toNat := rfl
        rw [hcb] at hb1
        refine tree_code lt LL SL b.toNat hlt hoki w1 _ hw1
          (by have := hall; simp only [List.length_append] at hb1 this ⊢; omega) F (by omega) H _ _
          fun w' hw' => ⟨_, Or.inl ⟨_, rfl, ⟨i + 1, rfl, by omega, ?_⟩, hmeas⟩, Yields.pure _ _ _⟩
        simpa [htake, ht, tb, tokenBits] using hw'
      | copy len dist =>
        rw [ht] at hoki hb1
<<<<<<< HEAD
        have hl3 := hoki.1
        have hl258 := hoki.2.1
        have hd32 := hoki.2.2.2.1
        simp only [TranslatedTokens.pack, sym_pack, dist_pack,
          show (len + 254 + 65536 * dist) % 65536 = len + 254 by omega,
          show (len + 254 + 65536 * dist) / 65536 % 65536 = dist by omega, pure_bind,
||||||| 6d184b52c7e
        obtain ⟨hl3, hl258, hd1, hd32, -, hcl, hcd⟩ := hoki
        obtain ⟨hrl, hlow, hhigh, hfit⟩ := length_row len hl3 hl258
        obtain ⟨hrd, hdlow, hdhigh, hdfit⟩ := distance_row dist hd1 hd32
        have hlr := length_rows_facts _ (List.getElem_mem hrl)
        have hdr := distance_rows_facts _ (List.getElem_mem hrd)
        rw [← rowAt_eq _ _ hrl] at hlow hhigh hfit hlr
        rw [← rowAt_eq _ _ hrd] at hdlow hdhigh hdfit hdr
        have hlen29 : lengthRows.length = 29 := rfl
        have hdist30 : distanceRows.length = 30 := rfl
        have hold : LensHold ⟨lenTab, Int32.ofNat 256⟩ lenL 256 := lenTab_hold
        have hlc := lenL_row len hl3 hl258
        have hll := lenL_lt (len - 3) (by omega)
        simp only [TranslatedTokens.pack, sym_pack,
          show (len + 254 + 65536 * dist) % 65536 = len + 254 by omega, pure_bind,
=======
        obtain ⟨hl3, hl258, hd1, hd32, -, hcl, hcd⟩ := hoki
        obtain ⟨hrl, hlow, hhigh, hfit⟩ := length_row len hl3 hl258
        obtain ⟨hrd, hdlow, hdhigh, hdfit⟩ := distance_row dist hd1 hd32
        have hlr := length_rows_facts _ (List.getElem_mem hrl)
        have hdr := distance_rows_facts _ (List.getElem_mem hrd)
        rw [← rowAt_eq _ _ hrl] at hlow hhigh hfit hlr
        rw [← rowAt_eq _ _ hrd] at hdlow hdhigh hdfit hdr
        have hold : LensHold ⟨lenTab, Int32.ofNat 256⟩ lenL 256 := lenTab_hold
        have hlc := lenL_row len hl3 hl258
        have hll := lenL_lt (len - 3) (by omega)
        simp only [TranslatedTokens.pack, sym_pack,
          show (len + 254 + 65536 * dist) % 65536 = len + 254 by omega, pure_bind,
>>>>>>> claude/lean-zlib-compress
          i32_lt (len + 254) 256 (by omega) (by omega), show ¬ len + 254 < 256 by omega, decide_false,
<<<<<<< HEAD
          Bool.false_eq_true, ↓reduceIte, i32_sub (len + 254) 254 (by omega), Nat.add_sub_cancel]
        obtain ⟨w2, hy, hw2⟩ := write_match_ok w1 _ hw1 lt dt LL DL SL SD W hlt hdt len dist hoki
          (by have := hall; simp only [tb, List.length_append] at hb1 this ⊢; omega) F (by omega) H
        exact ⟨_, Or.inl ⟨_, rfl, ⟨i + 1, rfl, by omega, by simpa [htake, ht, tb, List.append_assoc] using hw2⟩,
          hmeas⟩, Yields.bind hy (Yields.pure _ _ _)⟩
||||||| 6d184b52c7e
          Bool.false_eq_true, ↓reduceIte, i32_sub (len + 254) 257 (by omega),
          show len + 254 - 257 = len - 3 by omega]
        refine bind_ex (lens_get _ _ 256 hold (len - 3) (by omega) F H) ?_
        have hrl29 : rowOf lengthRows len < 29 := hlen29 ▸ hrl
        have hrd30 : rowOf distanceRows dist < 30 := hdist30 ▸ hrd
        simp only [TranslatedInflateCopy.cast_u8_i32, hlc, cast_lens (rowOf lengthRows len) (by omega), i32_add]
        have htb : tb (.copy len dist) = codeBits (lensArr LL SL) (257 + rowOf lengthRows len) ++
            (lsbBits (len - (rowAt lengthRows (rowOf lengthRows len)).low)
              (rowAt lengthRows (rowOf lengthRows len)).extra ++
            (codeBits (lensArr DL SD) (rowOf distanceRows dist) ++
              lsbBits (dist - (rowAt distanceRows (rowOf distanceRows dist)).low)
                (rowAt distanceRows (rowOf distanceRows dist)).extra)) := rfl
        rw [htb] at hb1
        have hall' := hall
        simp only [List.length_append, lsbBits_length] at hb1 hall'
        refine tree_code lt LL SL _ hlt hcl w1 _ hw1 (by simp only [List.length_append]; omega) F (by omega) H _ _
          fun w2 hw2 => ?_
        refine global_bind _ lengthRows 29 Row.extra (by decide) length_extra _ hrl29 F (by omega) H _ _ ?_
        simp only []
        refine extra_bits _ lengthRows 29 (by decide) length_base _ hrl29 _ w2 _ hw2 _
          (rowAt lengthRows (rowOf lengthRows len)).extra ?_ hfit hlr.2
          (by simp only [List.length_append]; omega) F (by omega) H _ _ fun w3 hw3 => ?_
        · generalize (rowAt lengthRows (rowOf lengthRows len)).low = lo at hlow hlr
          simp only [i32_sub lo 3 hlr.1, i32_sub (len - 3) (lo - 3) (by omega),
            show len - 3 - (lo - 3) = len - lo by omega, cast_i32_u32 (len - lo) (by omega)]
        simp only [dist_pack, show (len + 254 + 65536 * dist) / 65536 % 65536 = dist by omega, pure_bind]
        refine bind_ex (dist_code_ok dist F hd1 hd32 H) ?_
        refine tree_code dt DL SD _ hdt hcd w3 _ hw3 (by simp only [List.length_append, lsbBits_length]; omega) F
          (by omega) H _ _ fun w4 hw4 => ?_
        refine global_bind _ distanceRows 30 Row.extra (by decide) dist_extra _ hrd30 F (by omega) H _ _ ?_
        simp only []
        refine extra_bits _ distanceRows 30 (by decide) dist_base _ hrd30 _ w4 _ hw4 _
          (rowAt distanceRows (rowOf distanceRows dist)).extra ?_ hdfit hdr
          (by simp only [List.length_append, lsbBits_length]; omega) F (by omega) H _ _
          fun w5 hw5 => ⟨_, Or.inl ⟨_, rfl, ⟨i + 1, rfl, by omega, ?_⟩, hmeas⟩, Yields.pure _ _ _⟩
        · generalize (rowAt distanceRows (rowOf distanceRows dist)).low = lo at hdlow
          simp only [i32_sub dist lo hdlow, cast_i32_u32 (dist - lo) (by omega)]
        · simpa [htake, ht, htb, List.append_assoc] using hw5
=======
          Bool.false_eq_true, ↓reduceIte, i32_sub (len + 254) 257 (by omega),
          show len + 254 - 257 = len - 3 by omega]
        refine bind_ex (lens_get _ _ 256 hold (len - 3) (by omega) F H) ?_
        have hrl29 : rowOf lengthRows len < 29 := lengthRows_cover.1 ▸ hrl
        have hrd30 : rowOf distanceRows dist < 30 := distanceRows_cover.1 ▸ hrd
        simp only [TranslatedInflateCopy.cast_u8_i32, hlc, toNat_toUInt8 (v := rowOf lengthRows len) (by omega), i32_add]
        have htb : tb (.copy len dist) = codeBits (lensArr LL SL) (257 + rowOf lengthRows len) ++
            (lsbBits (len - (rowAt lengthRows (rowOf lengthRows len)).low)
              (rowAt lengthRows (rowOf lengthRows len)).extra ++
            (codeBits (lensArr DL SD) (rowOf distanceRows dist) ++
              lsbBits (dist - (rowAt distanceRows (rowOf distanceRows dist)).low)
                (rowAt distanceRows (rowOf distanceRows dist)).extra)) := rfl
        rw [htb] at hb1
        have hall' := hall
        simp only [List.length_append, lsbBits_length] at hb1 hall'
        refine tree_code lt LL SL _ hlt hcl w1 _ hw1 (by simp only [List.length_append]; omega) F (by omega) H _ _
          fun w2 hw2 => ?_
        refine global_bind _ lengthRows 29 Row.extra (by decide) length_extra _ hrl29 F (by omega) H _ _ ?_
        simp only []
        refine extra_bits _ lengthRows 29 (by decide) length_base _ hrl29 _ w2 _ hw2 _
          (rowAt lengthRows (rowOf lengthRows len)).extra ?_ hfit hlr.2
          (by simp only [List.length_append]; omega) F (by omega) H _ _ fun w3 hw3 => ?_
        · generalize (rowAt lengthRows (rowOf lengthRows len)).low = lo at hlow hlr
          simp only [i32_sub lo 3 hlr.1, i32_sub (len - 3) (lo - 3) (by omega),
            show len - 3 - (lo - 3) = len - lo by omega, cast_i32_u32 (len - lo) (by omega)]
        simp only [dist_pack, show (len + 254 + 65536 * dist) / 65536 % 65536 = dist by omega, pure_bind]
        refine bind_ex (dist_code_ok dist F hd1 hd32 H) ?_
        refine tree_code dt DL SD _ hdt hcd w3 _ hw3 (by simp only [List.length_append, lsbBits_length]; omega) F
          (by omega) H _ _ fun w4 hw4 => ?_
        refine global_bind _ distanceRows 30 Row.extra (by decide) dist_extra _ hrd30 F (by omega) H _ _ ?_
        simp only []
        refine extra_bits _ distanceRows 30 (by decide) dist_base _ hrd30 _ w4 _ hw4 _
          (rowAt distanceRows (rowOf distanceRows dist)).extra ?_ hdfit hdr
          (by simp only [List.length_append, lsbBits_length]; omega) F (by omega) H _ _
          fun w5 hw5 => ⟨_, Or.inl ⟨_, rfl, ⟨i + 1, rfl, by omega, ?_⟩, hmeas⟩, Yields.pure _ _ _⟩
        · generalize (rowAt distanceRows (rowOf distanceRows dist)).low = lo at hdlow
          simp only [i32_sub dist lo hdlow, cast_i32_u32 (dist - lo) (by omega)]
        · simpa [htake, ht, htb, List.append_assoc] using hw5
>>>>>>> claude/lean-zlib-compress
    · have hie : i = ts.length := by omega
      subst hie
      refine ⟨.done 0 (w1, Int32.ofNat ts.length), Or.inr ⟨0, _, rfl, by simpa using hw1⟩, ?_⟩
      simp only [i32_lt ts.length ts.length (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false,
        ↓reduceIte]
      exact Yields.pure _ _ _
  · rintro ⟨e, w1, i⟩ hw1
    simp only [i32_lit]
    refine tree_code lt LL SL 256 hlt h256 w1 _ hw1 (by simp only [List.length_append] at hall ⊢; omega) F
      (by omega) H _ _ fun w' hw' => ⟨((), w'), ?_, Yields.pure _ _ _⟩
    simpa [blockData, tb] using hw'

/-- info: 'TranslatedWriteTokens.write_tokens_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms write_tokens_ok

/-- info: 'TranslatedWriteTokens.write_match_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms write_match_ok

end TranslatedWriteTokens
