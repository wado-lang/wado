import TranslatedDynamicBlock

open Wado Translated Zlib Canonical Encode BlockWrite TranslatedStep TranslatedMatcher TranslatedHuffmanTree
  TranslatedHuffmanBuild TranslatedHuffmanCodes TranslatedCodeTables TranslatedBitWriter TranslatedWriteTokens
  TranslatedDynamicPlan TranslatedDynamicBlock

/-!
# `count_block_freqs` counts the symbols a block's tokens send

The counts it returns (`freqL`, `freqD`) are positive for every symbol a token
sends (`freq_ok`), which is what `write_dynamic_block_ok` asks of them.
-/

namespace TranslatedBlockFreqs

/-- The literal/length symbol a token sends. -/
def symL : Lz77.Token → Nat
  | .lit b => b.toNat
  | .copy len _ => 257 + rowOf lengthRows len

/-- The distance symbol a token sends, if any. -/
def symD : Lz77.Token → Option Nat
  | .lit _ => none
  | .copy _ dist => some (rowOf distanceRows dist)

/-- How often `ts` sends literal/length symbol `x`. -/
def cntL (ts : List Lz77.Token) (x : Nat) : Nat := ts.countP (symL · == x)

/-- How often `ts` sends literal/length symbol `x`, with the end-of-block code. -/
def freqL (ts : List Lz77.Token) (x : Nat) : Nat := cntL ts x + if x = 256 then 1 else 0

/-- How often `ts` sends distance symbol `x`. -/
def freqD (ts : List Lz77.Token) (x : Nat) : Nat := ts.countP (symD · == some x)

theorem bump (l : Ints) (c : Nat → Nat) (S : Nat) (h : IntsHold l (fun y => Int32.ofNat (c y)) S) (x : Nat)
    (hx : x < S) {β : Type} (k : Unit × Ints → M β) :
    ∃ l', IntsHold l' (fun y => Int32.ofNat (c y + if y = x then 1 else 0)) S ∧
      («core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/Index<i32>::index»
        l (Int32.ofNat x) >>= fun v =>
        «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
          l (Int32.ofNat x) (v + Int32.ofNat 1) >>= k) = k ((), l') := by
  obtain ⟨he, hh⟩ := ints_set l _ S h x hx (Int32.ofNat (c x + 1))
    (fun y => Int32.ofNat (c y + if y = x then 1 else 0)) (fun y _ => by by_cases e : y = x <;> simp [e])
  refine ⟨_, hh, ?_⟩
  rw [ints_get l _ S h x hx, pure_bind, i32_add, he, pure_bind]

theorem cnt_snoc (l : List Lz77.Token) (t : Lz77.Token) (x : Nat) :
    cntL (l ++ [t]) x = cntL l x + if x = symL t then 1 else 0 := by
  simp only [cntL, List.countP_append, List.countP_singleton, beq_iff_eq]
  by_cases h : x = symL t
  · simp [h]
  · simp [h, Ne.symm h]

theorem freqD_snoc (l : List Lz77.Token) (t : Lz77.Token) (x : Nat) :
    freqD (l ++ [t]) x = freqD l x + if symD t = some x then 1 else 0 := by
  simp only [freqD, List.countP_append, List.countP_singleton, beq_iff_eq]

open TranslatedTokens (pack) in
theorem count_block_freqs_ok (tl : TranslatedTokens.Ints) (ts : List Lz77.Token)
    (htl : TranslatedTokens.IntsHold tl (ts.map pack)) (hwf : ∀ t ∈ ts, FixedOk 32768 t) (hn : ts.length < 2 ^ 28)
    (F : Nat) (hF : ts.length + 5 < F) (H : Mem → Prop) :
    ∃ lf df, Yields F («core:deflate/count_block_freqs» tl (Int32.ofNat ts.length) ⟨lenTab, 256⟩ ⟨distTab, 512⟩)
      (lf, df) H ∧ IntsHold lf (fun x => Int32.ofNat (freqL ts x)) 286 ∧
      IntsHold df (fun x => Int32.ofNat (freqD ts x)) 30 := by
  suffices hs : ∃ r : Ints × Ints, (IntsHold r.1 (fun x => Int32.ofNat (freqL ts x)) 286 ∧
      IntsHold r.2 (fun x => Int32.ofNat (freqD ts x)) 30) ∧
      Yields F («core:deflate/count_block_freqs» tl (Int32.ofNat ts.length) ⟨lenTab, 256⟩ ⟨distTab, 512⟩) r H by
    obtain ⟨⟨lf, df⟩, ⟨h1, h2⟩, hy⟩ := hs
    exact ⟨lf, df, hy, h1, h2⟩
  obtain ⟨l0, hl0, hh0⟩ := ints_filled 286 (by omega) (Int32.ofNat 0)
  obtain ⟨d0, hd0, hdd0⟩ := ints_filled 30 (by omega) (Int32.ofNat 0)
  simp only [«core:deflate/count_block_freqs», «core:deflate/count_block_freqs$loop_1».eq_unfold, i32_lit, hl0, hd0, pure_bind]
  refine loop_bind_measure (l0, d0, Int32.ofNat 0) _ _
    (fun st => ∃ i, i ≤ ts.length ∧ st.2.2 = Int32.ofNat i ∧
      IntsHold st.1 (fun x => Int32.ofNat (cntL (ts.take i) x)) 286 ∧
      IntsHold st.2.1 (fun x => Int32.ofNat (freqD (ts.take i) x)) 30)
    (fun st => ts.length - st.2.2.toBitVec.toNat)
    (fun r => IntsHold r.2.1 (fun x => Int32.ofNat (cntL ts x)) 286 ∧
      IntsHold r.2.2.1 (fun x => Int32.ofNat (freqD ts x)) 30) F ?_
    ⟨0, Nat.zero_le _, rfl, hh0.congr fun x _ => by simp [cntL],hdd0.congr fun x _ => by simp [freqD]⟩
    (by show ts.length - (Int32.ofNat 0).toBitVec.toNat < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
  · rintro ⟨a, b, j⟩ ⟨i, hi, hj, ha, hb⟩
    simp only at hj ha hb
    subst hj
    by_cases hin : i < ts.length
    · have hmeas : ts.length - (Int32.ofNat (i + 1)).toBitVec.toNat < ts.length - (Int32.ofNat i).toBitVec.toNat := by
        rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
      have htake : ts.take (i + 1) = ts.take i ++ [ts[i]] := List.take_succ_eq_append_getElem hin
      have hwi := hwf ts[i] (List.getElem_mem hin)
      simp only [i32_lt i ts.length (by omega) (by omega), hin, decide_true, Bool.not_true, Bool.false_eq_true,
        ↓reduceIte, tok_get tl _ htl i (by simp; omega), List.getElem_map, pure_bind, i32_add]
      cases ht : ts[i] with
      | lit c =>
        have hc := c.toNat_lt
        simp only [TranslatedTokens.pack, sym_pack, Nat.mod_eq_of_lt (show c.toNat < 65536 by omega), pure_bind,
          i32_lt c.toNat 256 (by omega) (by omega), hc, decide_true, ↓reduceIte]
        obtain ⟨a', ha', he⟩ := bump a _ 286 ha c.toNat (by omega)
          (fun x => pure (Step.next (x.snd, b, Int32.ofNat (i + 1))))
        rw [he]
        refine ⟨_, Or.inl ⟨_, rfl, ⟨i + 1, by omega, rfl, ha'.congr fun x _ => ?_, hb.congr fun x _ => ?_⟩, hmeas⟩,
          Yields.pure _ _ _⟩
        · rw [htake, ht, cnt_snoc]; rfl
        · rw [htake, ht, freqD_snoc]; simp [symD]
      | copy len dist =>
        rw [ht] at hwi
        obtain ⟨hl3, hl258, hd1, hd32, -⟩ := hwi
        obtain ⟨hrl, -⟩ := length_row len hl3 hl258
        obtain ⟨hrd, -⟩ := distance_row dist hd1 hd32
        rw [lengthRows_cover.1] at hrl
        rw [distanceRows_cover.1] at hrd
        have hlc := lenL_row len hl3 hl258
        simp only [TranslatedTokens.pack, sym_pack,
          show (len + 254 + 65536 * dist) % 65536 = len + 254 by omega, pure_bind,
          i32_lt (len + 254) 256 (by omega) (by omega), show ¬ len + 254 < 256 by omega, decide_false,
          Bool.false_eq_true, ↓reduceIte, i32_sub (len + 254) 257 (by omega),
          show len + 254 - 257 = len - 3 by omega]
        refine bind_ex (lens_get _ _ 256 lenTab_hold (len - 3) (by omega) F H) ?_
        simp only [TranslatedInflateCopy.cast_u8_i32, hlc, toNat_toUInt8 (v := rowOf lengthRows len) (by omega), i32_add]
        obtain ⟨a', ha', he⟩ := bump a _ 286 ha (257 + rowOf lengthRows len) (by omega) (fun x => do
<<<<<<< HEAD
          let d ← «core:zlib/token_dist» (Int32.ofNat (len + 254 + 65536 * dist))
          let d ← «core:zlib/dist_code» { repr := distTab, used := Int32.ofNat 512 } d
          let v ← «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/Index<i32>::index» b d
||||||| 2a7dc14b243
          let d ← «core:zlib/token_dist» (Int32.ofNat (len + 254 + 65536 * dist))
          let d ← «core:zlib/dist_code» { repr := distTab, used := Int32.ofNat 512 } d
          let v ← «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value» b d
=======
          let d ← «core:deflate/token_dist» (Int32.ofNat (len + 254 + 65536 * dist))
          let d ← «core:deflate/dist_code» { repr := distTab, used := Int32.ofNat 512 } d
          let v ← «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value» b d
>>>>>>> origin/main
          let y ← «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» b d (v + Int32.ofNat 1)
          pure (Step.next (x.snd, y.snd, Int32.ofNat (i + 1))))
        rw [he]
        simp only [dist_pack, show (len + 254 + 65536 * dist) / 65536 % 65536 = dist by omega, pure_bind]
        refine bind_ex (dist_code_ok dist F hd1 hd32 H) ?_
        obtain ⟨b', hb', he'⟩ := bump b _ 30 hb (rowOf distanceRows dist) hrd
          (fun y => pure (Step.next (a', y.snd, Int32.ofNat (i + 1))))
        rw [he']
        refine ⟨_, Or.inl ⟨_, rfl, ⟨i + 1, by omega, rfl, ha'.congr fun x _ => ?_, hb'.congr fun x _ => ?_⟩, hmeas⟩,
          Yields.pure _ _ _⟩
        · rw [htake, ht, cnt_snoc]; rfl
        · rw [htake, ht, freqD_snoc]; simp [symD, eq_comm]
    · obtain rfl : i = ts.length := by omega
      refine ⟨.done 0 (a, b, Int32.ofNat ts.length), Or.inr ⟨0, _, rfl, ?_, ?_⟩, ?_⟩
      · simpa using ha
      · simpa using hb
      simp only [i32_lt ts.length ts.length (by omega) (by omega), Nat.lt_irrefl, decide_false, Bool.not_false,
        ↓reduceIte]
      exact Yields.pure _ _ _
  · rintro ⟨_, a, b, _⟩ ⟨ha, hb⟩
    obtain ⟨a', ha', he⟩ := bump a _ 286 ha 256 (by omega) (fun y => pure (y.snd, b))
    simp only
    rw [he]
    exact ⟨_, ⟨ha'.congr fun x _ => by simp [freqL], hb⟩, Yields.pure _ _ _⟩

/-- The counts are positive for every symbol a token of `ts` sends. -/
theorem freq_ok (ts : List Lz77.Token) (t : Lz77.Token) (ht : t ∈ ts) (hw : FixedOk 32768 t) :
    FreqOk (freqL ts) (freqD ts) 32768 t := by
  cases t with
  | lit c =>
    have : 0 < cntL ts c.toNat := List.countP_pos_iff.mpr ⟨_, ht, by simp [symL]⟩
    simp only [FreqOk, freqL]; omega
  | copy len dist =>
    obtain ⟨h3, h258, h1, h32, -⟩ := hw
    have hl : 0 < cntL ts (257 + rowOf lengthRows len) := List.countP_pos_iff.mpr ⟨_, ht, by simp [symL]⟩
    have hd : 0 < freqD ts (rowOf distanceRows dist) := List.countP_pos_iff.mpr ⟨_, ht, by simp [symD]⟩
    exact ⟨h3, h258, h1, h32, h32, by simp only [freqL]; omega, hd⟩

theorem freqL_le (ts : List Lz77.Token) (x : Nat) : freqL ts x ≤ ts.length + 1 := by
  have : cntL ts x ≤ ts.length := List.countP_le_length
  simp only [freqL]; split <;> omega

theorem freqD_le (ts : List Lz77.Token) (x : Nat) : freqD ts x ≤ ts.length := List.countP_le_length

end TranslatedBlockFreqs
