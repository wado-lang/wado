import TranslatedDynamicPlan
import TranslatedFixedBlock

open Wado Translated Zlib Canonical Encode BlockWrite TranslatedStep TranslatedMatcher TranslatedHuffmanTree
  TranslatedHuffmanBuild TranslatedHuffmanCodes TranslatedHuffmanLimit TranslatedRle TranslatedCodeTables
  TranslatedGzipWrite TranslatedBitWriter TranslatedWriteTokens TranslatedFixedBlock TranslatedDynamicPlan

/-!
# `write_dynamic_block` writes a dynamic block of section 3.2.7

Given a plan for header `d` (`PlanFor`) and tokens whose symbols the
frequencies counted (`FreqOk`), `write_dynamic_block` writes
`dynamicBlock true d ts`: the header, then the tokens in the codes of the
plan's trees, which `write_tokens` holds to the header's shorter lengths.
-/

namespace TranslatedDynamicBlock

theorem cast_lens_u32 (n : Nat) (h : n < 256) : (Wado.cast n.toUInt8 : UInt32) = UInt32.ofNat n := by
  rw [cast_u8_u32]
  apply UInt32.toNat_inj.mp
  simp only [UInt8.toNat_toUInt32, toNat_toUInt8 h, UInt32.toNat_ofNat']
  omega

/-- The frequencies count every symbol a token sends. -/
def FreqOk (fL fD : Nat → Nat) (W : Nat) : Lz77.Token → Prop
  | .lit b => 0 < fL b.toNat
  | .copy len dist => 3 ≤ len ∧ len ≤ 258 ∧ 1 ≤ dist ∧ dist ≤ 32768 ∧ dist ≤ W ∧
      0 < fL (257 + rowOf lengthRows len) ∧ 0 < fD (rowOf distanceRows dist)

theorem codeBits_trunc (L : Nat → Nat) (n S s : Nat) (hnS : n ≤ S) (hz : ∀ x, n ≤ x → x < S → L x = 0)
    (hs : s < n) : codeBits (lensArr L n) s = codeBits (lensArr L S) s := by
  have hb : ∀ l, blCount (lensArr L n) l = blCount (lensArr L S) l := by
    intro l
    by_cases h : l = 0
    · simp [blCount, h]
    · simp only [blCount, h, ↓reduceIte, withLength_trunc L n S l hnS hz (by omega)]
  simp only [codeBits, code_lensArr L n s hs, code_lensArr L S s (by omega), lensArr_get L n s hs,
    lensArr_get L S s (by omega)]
  congr 3
  exact funext hb

/-- A symbol of nonzero frequency has a code among the first `n` lengths. -/
theorem hasCode_of (L f : Nat → Nat) (n S : Nat) (hfit : ∀ x, x < S → (0 < f x → 1 ≤ L x) ∧ L x ≤ 15)
    (hz : ∀ x, n ≤ x → x < S → L x = 0) (s : Nat) (hs : s < S) (hf : 0 < f s) : HasCode (lensArr L n) s := by
  have h1 := (hfit s hs).1 hf
  have h2 := (hfit s hs).2
  have hsn : s < n := Classical.byContradiction fun h => by have := hz s (by omega) hs; omega
  refine ⟨by rw [lensArr_size]; exact hsn, ?_, ?_⟩ <;> rw [lensArr_get _ _ _ hsn]
  · exact h1
  · simp only [maxBits]; exact h2

theorem bits_bind {β : Type} (w : BW) (bs : List Bool) (h : Holds w bs) (v count : Nat) (hv : v < 2 ^ count)
    (hc : count ≤ 32) (hs : bs.length + count < 2 ^ 30) (F : Nat) (hF : 4 < F) (H : Mem → Prop)
    (k : Unit × BW → M β) (R : β → Prop)
    (hk : ∀ w', Holds w' (bs ++ lsbBits v count) → ∃ b, R b ∧ Yields F (k ((), w')) b H) :
    ∃ b, R b ∧ Yields F («core:zlib/core:zlib/BitWriter::write_bits» w (UInt32.ofNat v) (Int32.ofNat count) >>= k)
      b H := by
  obtain ⟨w', hy, hw'⟩ := write_bits_ok F hF w bs h v count hv hc hs
  obtain ⟨b, hb, hk'⟩ := hk w' hw'
  exact ⟨b, hb, Yields.bind (hy.mono fun _ _ => trivial) hk'⟩

theorem flat3 (l : List Nat) : (l.flatMap (lsbBits · 3)).length = 3 * l.length := by
  induction l with
  | nil => rfl
  | cons x l ih => simp only [List.flatMap_cons, List.length_append, lsbBits_length, ih, List.length_cons]; omega

theorem ints_has_get (l : Ints) (vs : List Int32) (h : IntsHas l vs) (x : Nat) (hx : x < vs.length) :
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      l (Int32.ofNat x) = pure vs[x] := by
  have hs := h.cap
  have hz := h.size
  have hg := h.get x hx
  rw [getElem!_pos l.repr x (by omega)] at hg
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>::len», h.used, Builtin.array_get_value,
    Int32.toInt_ofNat_of_lt (show x < 2 ^ 31 by omega), Int.toNat_natCast, getElem?_pos l.repr x (by omega), hg,
    i32_lit, i32_le 0 x (by omega) (by omega), i32_lt x vs.length (by omega) (by omega), Nat.zero_le, hx,
    decide_true, Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind,
    i32_lt x 0 (by omega) (by omega), Nat.not_lt_zero]
  rfl

theorem apply_size (acc : Array Nat) (o : LenOp) (h : o.Ok acc) : acc.size < (o.apply acc).size := by
  cases o <;> simp_all [LenOp.apply, LenOp.Ok] <;> omega

/-- Instructions that fit are fewer than the lengths they write, and each has a
code and a count in range. -/
theorem opsOk_at (clL : Array Nat) (total : Nat) : ∀ (ops : List LenOp) (acc : Array Nat),
    OpsOk clL total acc ops → acc.size + ops.length ≤ total ∧
      ∀ i (hi : i < ops.length), HasCode clL ops[i].sym ∧ ∃ a, ops[i].Ok a
  | [], acc, h => ⟨by simp only [OpsOk] at h; simp only [List.length_nil]; omega, fun i hi => absurd hi (by simp)⟩
  | o :: ops, acc, ⟨hc, hok, hlt, _, hr⟩ => by
    obtain ⟨ih1, ih2⟩ := opsOk_at clL total ops _ hr
    have := apply_size acc o hok
    refine ⟨by simp only [List.length_cons]; omega, fun i hi => ?_⟩
    cases i with
    | zero => exact ⟨hc, acc, hok⟩
    | succ i => exact ih2 i (by simpa using hi)

theorem flat_take_le {α : Type} (f : α → List Bool) (l : List α) (k : Nat) :
    ((l.take k).flatMap f).length ≤ (l.flatMap f).length := by
  conv => rhs; rw [← List.take_append_drop k l]
  rw [List.flatMap_append, List.length_append]
  omega

theorem next_cps {σ : Type} {F : Nat} {H : Mem → Prop} {m : M (Step σ)} {Q : BW → Prop} {f : BW → σ}
    (h : ∃ b, (∃ s', Q s' ∧ b = .next (f s')) ∧ Yields F m b H) : ∃ s', Q s' ∧ Yields F m (.next (f s')) H := by
  obtain ⟨_, ⟨s', h1, rfl⟩, hy⟩ := h
  exact ⟨s', h1, hy⟩

theorem codeBits_le_bits (clL : Array Nat) (o : LenOp) : (codeBits clL o.sym).length ≤ (o.bits clL).length := by
  cases o <;> simp [LenOp.bits, LenOp.sym]

theorem length_rows_size : lengthRows.length = 29 := rfl
theorem distance_rows_size : distanceRows.length = 30 := rfl

/-- A counted token has codes in the trees `write_tokens` is given, and they
send the bits of the header's shorter codes. -/
theorem token_ok (LL DL fL fD : Nat → Nat) (nl nd W : Nat) (hnl : nl ≤ 286) (hnd : nd ≤ 30)
    (hfitL : ∀ x, x < 286 → (0 < fL x ↔ 1 ≤ LL x) ∧ LL x ≤ 15) (hzL : ∀ x, nl ≤ x → x < 286 → LL x = 0)
    (hfitD : ∀ x, x < 30 → (0 < fD x → 1 ≤ DL x) ∧ DL x ≤ 15) (hzD : ∀ x, nd ≤ x → x < 30 → DL x = 0)
    (t : Lz77.Token) (ht : FreqOk fL fD W t) :
    TokenOk (lensArr LL 286) (lensArr DL 30) W t ∧
      tokenBits (lensArr LL 286) (lensArr DL 30) t = tokenBits (lensArr LL nl) (lensArr DL nd) t := by
  have hfL : ∀ x, x < 286 → (0 < fL x → 1 ≤ LL x) ∧ LL x ≤ 15 := fun x hx => ⟨(hfitL x hx).1.mp, (hfitL x hx).2⟩
  have below : ∀ (L f : Nat → Nat) (n S s : Nat), (∀ x, x < S → (0 < f x → 1 ≤ L x) ∧ L x ≤ 15) →
      (∀ x, n ≤ x → x < S → L x = 0) → s < S → 0 < f s → s < n := fun L f n S s hfit hz hs hf => by
    have := (hasCode_of L f n S hfit hz s hs hf).1
    rwa [lensArr_size] at this
  cases t with
  | lit b =>
    have hb : b.toNat < 286 := by have := b.toNat_lt; omega
    refine ⟨hasCode_of LL fL 286 286 hfL (fun x h1 h2 => absurd h2 (by omega)) _ hb ht, ?_⟩
    simp only [tokenBits]
    exact (codeBits_trunc LL nl 286 _ hnl hzL (below LL fL nl 286 _ hfL hzL hb ht)).symm
  | copy len dist =>
    obtain ⟨h3, h258, h1d, h32k, hw, hfl, hfd⟩ := ht
    obtain ⟨hr, -⟩ := length_row len h3 h258
    obtain ⟨hq, -⟩ := distance_row dist h1d h32k
    rw [length_rows_size] at hr
    rw [distance_rows_size] at hq
    refine ⟨⟨h3, h258, h1d, h32k, hw, hasCode_of LL fL 286 286 hfL (fun x h1 h2 => absurd h2 (by omega)) _
      (by omega) hfl, hasCode_of DL fD 30 30 hfitD (fun x h1 h2 => absurd h2 (by omega)) _ hq hfd⟩, ?_⟩
    simp only [tokenBits]
    rw [← codeBits_trunc LL nl 286 _ hnl hzL (below LL fL nl 286 _ hfL hzL (by omega) hfl),
      ← codeBits_trunc DL nd 30 _ hnd hzD (below DL fD nd 30 _ hfitD hzD hq hfd)]

theorem flatMap_congr {α β : Type} (l : List α) (f g : α → List β) (h : ∀ x ∈ l, f x = g x) :
    l.flatMap f = l.flatMap g := by
  induction l with
  | nil => rfl
  | cons x l ih =>
    simp only [List.flatMap_cons, h x List.mem_cons_self, ih fun y hy => h y (List.mem_cons_of_mem x hy)]

open TranslatedTokens (pack) in
theorem write_dynamic_block_ok (w : BW) (bs : List Bool) (hw : Holds w bs) (tl : TranslatedTokens.Ints)
    (ts : List Lz77.Token) (htl : TranslatedTokens.IntsHold tl (ts.map pack)) (p : «core:zlib/DynamicPlan»)
    (fL fD : Nat → Nat) (d : Dyn) (LL DL BL : Nat → Nat) (hp : PlanFor p fL fD d LL DL BL) (W : Nat)
    (hok : ∀ t ∈ ts, FreqOk fL fD W t) (hbits : bs.length + (dynamicBlock true d ts).length < 2 ^ 30)
    (hn : ts.length < 2 ^ 28) (F : Nat) (hF : ts.length + 400 < F) (H : Mem → Prop) :
    ∃ w', Yields F («core:zlib/write_dynamic_block» w tl (Int32.ofNat ts.length) p ⟨lenTab, 256⟩ ⟨distTab, 512⟩)
      ((), w') H ∧ Holds w' (bs ++ dynamicBlock true d ts) := by
  obtain ⟨hd, hlit, hdist, hcl, hfitL, hzL, hfitD, hzD, hd30, hlt, hdt, hbt, hbl, hrle, hext, hnlit, hndist, hnbl,
    hclEq⟩ := hp
  suffices hs : ∃ r : Unit × BW, Holds r.2 (bs ++ dynamicBlock true d ts) ∧
      Yields F («core:zlib/write_dynamic_block» w tl (Int32.ofNat ts.length) p ⟨lenTab, 256⟩ ⟨distTab, 512⟩) r H by
    obtain ⟨⟨_, w'⟩, hr, hy⟩ := hs
    exact ⟨w', hy, hr⟩
  simp only [«core:zlib/write_dynamic_block», i32_lit, u32_lit]
  simp only [dynamicBlock, Dyn.bits, List.length_cons, List.length_append, lsbBits_length] at hbits
  refine header_bits w bs hw (by omega) F (by omega) H 2 (by decide) _ _ fun w2 hw2 => ?_
  have h257 : 257 ≤ d.hlit := hd.1
  have h286 : d.hlit ≤ 286 := hd.2.1
  have hd1 : 1 ≤ d.hdist := hd.2.2.1
  have hd32 : d.hdist ≤ 32 := hd.2.2.2.1
  have hc4 : 4 ≤ d.cl.length := hd.2.2.2.2.1
  have hc19 : d.cl.length ≤ 19 := hd.2.2.2.2.2.1
  simp only [hnlit, hndist, hnbl, i32_sub _ _ h257, i32_sub _ _ hd1, i32_sub _ _ hc4,
    cast_i32_u32 _ (show d.hlit - 257 < 2 ^ 31 by omega), cast_i32_u32 _ (show d.hdist - 1 < 2 ^ 31 by omega),
    cast_i32_u32 _ (show d.cl.length - 4 < 2 ^ 31 by omega)]
  refine bits_bind w2 _ hw2 _ 5 (by omega) (by decide) (by simp [lsbBits_length]; omega) F (by omega) H _ _ fun w3 hw3 => ?_
  refine bits_bind w3 _ hw3 _ 5 (by omega) (by decide) (by simp [lsbBits_length]; omega) F (by omega) H _ _
    fun w4 hw4 => ?_
  refine bits_bind w4 _ hw4 _ 4 (by omega) (by decide) (by simp [lsbBits_length]; omega) F (by omega) H _ _
    fun w5 hw5 => ?_
  have hcl8 : ∀ x ∈ d.cl, x < 8 := hd.2.2.2.2.2.2.1
  rw [flat3] at hbits
  generalize hB5 : bs ++ true :: lsbBits 2 2 ++ lsbBits (d.hlit - 257) 5 ++ lsbBits (d.hdist - 1) 5 ++
    lsbBits (d.cl.length - 4) 4 = B5 at hw5
  have hB5l : B5.length = bs.length + 17 := by subst hB5; simp [lsbBits_length]
  refine for_bind d.cl.length (by omega) (fun j w => Holds w (B5 ++ (d.cl.take j).flatMap (lsbBits · 3)))
    _ (by simp only [List.take_zero, List.flatMap_nil, List.append_nil]; exact hw5) _ F (by omega) ?_ ?_ _ _ ?_
  · intro i s hi hs
    have hord := order_lt i (by omega)
    have hci : d.cl[i] = BL codeLengthOrder[i]! := by
      rw [List.getElem_of_eq hclEq hi]
      simp
    have h8 : BL codeLengthOrder[i]! < 8 := hci ▸ hcl8 _ (List.getElem_mem hi)
    simp only [i32_lt i d.cl.length (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true,
      ↓reduceIte, bl_order_eq, pure_bind, ints_get _ _ 19 bl_order_hold i (by omega)]
    obtain ⟨b, hb, hy⟩ := bits_bind s _ hs (BL codeLengthOrder[i]!) 3 (by omega) (by decide)
      (by rw [List.length_append, flat3, List.length_take, hB5l]; omega) F (by omega) H (fun x => pure (Step.next (x.snd, Int32.ofNat i + Int32.ofNat 1)))
      (fun st => ∃ s', Holds s' (B5 ++ (d.cl.take (i + 1)).flatMap (lsbBits · 3)) ∧
        st = .next (s', Int32.ofNat (i + 1)))
      (fun w' hw' => ⟨_, ⟨w', by rw [List.take_succ_eq_append_getElem hi, hci]; simpa using hw', by rw [i32_add]⟩,
        Yields.pure _ _ _⟩)
    obtain ⟨s', hs', rfl⟩ := hb
    refine ⟨s', hs', Yields.bind (lens_get _ BL 19 hbl _ hord F H) ?_⟩
    rw [cast_lens_u32 _ (by omega)]
    exact hy
  · intro s _
    simp only [i32_lt d.cl.length d.cl.length (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false,
      ↓reduceIte]
    exact ⟨_, Yields.pure _ _ _⟩
  intro _ w6 hw6
  rw [List.take_length] at hw6
  simp only
  obtain ⟨hlen, hat⟩ := opsOk_at d.clL (d.hlit + d.hdist) d.ops #[] hd.2.2.2.2.2.2.2.2.1
  simp only [List.size_toArray, List.length_nil, Nat.zero_add] at hlen
  generalize hB6 : B5 ++ d.cl.flatMap (lsbBits · 3) = B6 at hw6
  have hB6l : B6.length = bs.length + 17 + 3 * d.cl.length := by subst hB6; rw [List.length_append, flat3, hB5l]
  refine for_bind d.ops.length (by omega) (fun j w => Holds w (B6 ++ (d.ops.take j).flatMap (LenOp.bits d.clL)))
    _ (by simp only [List.take_zero, List.flatMap_nil, List.append_nil]; exact hw6) _ F (by omega) ?_ ?_ _ _ ?_
  · intro i s hi hs
    obtain ⟨hc, a, hoa⟩ := hat i hi
    have hsym : d.ops[i].sym < 19 := by have := hc.1; rwa [hcl, lensArr_size] at this
    have hfl := flat_take_le (LenOp.bits d.clL) d.ops (i + 1)
    rw [List.take_succ_eq_append_getElem hi, List.flatMap_append, List.flatMap_singleton, List.length_append] at hfl
    simp only [filled_len _ _ hrle, symBytes_size, pure_bind, i32_lt i d.ops.length (by omega) (by omega), hi,
      decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
      filled_get _ _ hrle i (by rw [symBytes_size]; exact hi), symBytes_get _ _ hi, TranslatedInflateCopy.cast_u8_i32,
      toNat_toUInt8 (show d.ops[i].sym < 256 by omega), i32_add,
      ints_has_get _ _ hext i (by simp [extInts]; exact hi), extInts, List.getElem_map]
    apply next_cps (Q := fun w => Holds w (B6 ++ (d.ops.take (i + 1)).flatMap (LenOp.bits d.clL)))
      (f := fun w => (w, Int32.ofNat (i + 1)))
    rw [List.take_succ_eq_append_getElem hi, List.flatMap_append, List.flatMap_singleton, hcl]
    rw [hcl] at hc hfl hs hbits
    generalize d.ops[i] = o at hc hoa hsym hfl
    have hcb := codeBits_le_bits (lensArr BL 19) o
    refine tree_code p.bl_tree BL 19 o.sym hbt hc s _ hs (by simp only [List.length_append] at hcb ⊢; omega)
      F (by omega) H _ _ fun w' hw' => ?_
    cases o with
    | len l =>
      simp only [LenOp.Ok] at hoa
      simp only [LenOp.sym, i32_beq l 16 (by omega) (by omega), i32_beq l 17 (by omega) (by omega),
        i32_beq l 18 (by omega) (by omega), show ¬l = 16 by omega, show ¬l = 17 by omega, show ¬l = 18 by omega,
        decide_false, Bool.false_eq_true, ↓reduceIte]
      exact ⟨_, ⟨w', by simp only [LenOp.bits, ← List.append_assoc]; exact hw', rfl⟩, Yields.pure _ _ _⟩
    | rep n =>
      simp only [LenOp.Ok] at hoa
      simp only [LenOp.bits, List.length_append, lsbBits_length] at hfl
      simp only [LenOp.sym, opExtra, beq_self_eq_true, ↓reduceIte, cast_i32_u32 (n - 3) (by omega)]
      exact bits_bind w' _ hw' (n - 3) 2 (by omega) (by decide) (by simp only [List.length_append, LenOp.sym]; omega) F
        (by omega) H _ _ fun w'' hw'' =>
          ⟨_, ⟨w'', by simp only [LenOp.bits, ← List.append_assoc]; exact hw'', rfl⟩, Yields.pure _ _ _⟩
    | zeros n =>
      simp only [LenOp.Ok] at hoa
      simp only [LenOp.bits, List.length_append, lsbBits_length] at hfl
      simp only [LenOp.sym, opExtra, i32_beq 17 16 (by omega) (by omega), beq_self_eq_true, decide_false,
        Nat.reduceEqDiff, Bool.false_eq_true, ↓reduceIte, cast_i32_u32 (n - 3) (by omega)]
      exact bits_bind w' _ hw' (n - 3) 3 (by omega) (by decide) (by simp only [List.length_append, LenOp.sym]; omega) F
        (by omega) H _ _ fun w'' hw'' =>
          ⟨_, ⟨w'', by simp only [LenOp.bits, ← List.append_assoc]; exact hw'', rfl⟩, Yields.pure _ _ _⟩
    | zerosLong n =>
      simp only [LenOp.Ok] at hoa
      simp only [LenOp.bits, List.length_append, lsbBits_length] at hfl
      simp only [LenOp.sym, opExtra, i32_beq 18 16 (by omega) (by omega), i32_beq 18 17 (by omega) (by omega),
        beq_self_eq_true, decide_false, Nat.reduceEqDiff, Bool.false_eq_true, ↓reduceIte,
        cast_i32_u32 (n - 11) (by omega)]
      exact bits_bind w' _ hw' (n - 11) 7 (by omega) (by decide) (by simp only [List.length_append, LenOp.sym]; omega) F
        (by omega) H _ _ fun w'' hw'' =>
          ⟨_, ⟨w'', by simp only [LenOp.bits, ← List.append_assoc]; exact hw'', rfl⟩, Yields.pure _ _ _⟩
  · intro s _
    simp only [filled_len _ _ hrle, symBytes_size, pure_bind, i32_lt d.ops.length d.ops.length (by omega) (by omega),
      Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
    exact ⟨_, Yields.pure _ _ _⟩
  intro _ w7 hw7
  rw [List.take_length] at hw7
  have h256 := hd.2.2.2.2.2.2.2.2.2.1
  rw [hlit] at h256
  obtain ⟨h256s, h256a, h256b⟩ := h256
  rw [lensArr_size] at h256s
  rw [lensArr_get _ _ _ h256s] at h256a h256b
  have htok := fun t ht => token_ok LL DL fL fD d.hlit d.hdist W h286 hd30 hfitL hzL hfitD hzD t (hok t ht)
  have hdata : blockData (lensArr LL 286) (lensArr DL 30) ts = blockData d.litL d.distL ts := by
    simp only [blockData, hlit, hdist]
    rw [flatMap_congr ts _ _ fun t ht => (htok t ht).2, codeBits_trunc LL d.hlit 286 256 h286 hzL h256s]
  obtain ⟨w8, hy, hw8⟩ := write_tokens_ok w7 _ hw7 tl ts htl p.lit_tree p.dist_tree LL DL 286 30 W hlt hdt
    (fun t ht => (htok t ht).1)
    ⟨by rw [lensArr_size]; omega, by rw [lensArr_get _ _ _ (by omega)]; exact h256a,
      by rw [lensArr_get _ _ _ (by omega)]; exact h256b⟩
    (by rw [hdata, List.length_append, hB6l]; omega) hn F (by omega) H
  refine ⟨((), w8), ?_, Yields.bind hy (Yields.pure _ _ _)⟩
  rw [hdata] at hw8
  subst hB6 hB5
  simpa [dynamicBlock, Dyn.bits] using hw8

/-- info: 'TranslatedDynamicBlock.write_dynamic_block_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms write_dynamic_block_ok

end TranslatedDynamicBlock
