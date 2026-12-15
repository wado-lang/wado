import TranslatedWriteTokens

open Wado Translated Zlib Canonical Encode BlockWrite TranslatedStep TranslatedMatcher TranslatedHuffmanTree
  TranslatedHuffmanBuild TranslatedHuffmanCodes TranslatedCodeTables TranslatedBitWriter TranslatedWriteTokens

/-!
# `write_fixed_block` writes a fixed block of section 3.2.6
-/

namespace TranslatedFixedBlock

/-- The fixed literal/length code lengths of section 3.2.6. -/
def fixLit (v : Nat) : Nat := if v < 144 then 8 else if v < 256 then 9 else if v < 280 then 7 else 8

def fixLitTab : Array UInt8 := ((List.range 288).map fun v => (fixLit v).toUInt8).toArray
def fixDistTab : Array UInt8 := (List.replicate 30 (5 : Nat)).map (·.toUInt8) |>.toArray

set_option maxRecDepth 100000 in
theorem fixed_lengths_run (mem : Mem) (F : Nat) :
    «core:zlib/build_fixed_lengths» mem (F + 300) = .ok ((⟨fixLitTab, 288⟩, ⟨fixDistTab, 30⟩), mem) := by
  rfl

theorem lit_arr : lensArr fixLit 288 = fixedLitArr := by decide +kernel

/-- The encoder's fixed distance code: 30 symbols of 5 bits, which the spec's
32 extend without moving a code. -/
def fixDist (_ : Nat) : Nat := 5

theorem dist_code_eq (s : Nat) (h : s < 30) : codeBits (lensArr fixDist 30) s = codeBits fixedDistArr s := by
  revert s; decide +kernel

theorem fixed_lengths_ok (F : Nat) (hF : 300 ≤ F) (H : Mem → Prop) :
    Yields F «core:zlib/build_fixed_lengths» (⟨fixLitTab, 288⟩, ⟨fixDistTab, 30⟩) H := by
  obtain ⟨G, rfl⟩ : ∃ G, F = G + 300 := ⟨F - 300, by omega⟩
  exact fun mem _ => fixed_lengths_run mem G

theorem lit_hold : LensHold ⟨fixLitTab, 288⟩ fixLit 288 :=
  ⟨rfl, by simp [fixLitTab], by decide, fun x hx => by
    rw [getElem!_pos _ x (by simpa [fixLitTab] using hx)]; simp [fixLitTab]⟩

theorem dist_hold : LensHold ⟨fixDistTab, 30⟩ fixDist 30 :=
  ⟨rfl, by simp [fixDistTab], by decide, fun x hx => by
    rw [getElem!_pos _ x (by simpa [fixDistTab] using hx)]
    simp only [fixDistTab, List.map_replicate, List.getElem_toArray, List.getElem_replicate, fixDist]⟩

theorem fixed_ltree_ok (F : Nat) (hF : 650 ≤ F) (H : Mem → Prop) :
    ∃ tl, Yields F «core:zlib/build_fixed_ltree» tl H ∧ IntsHold tl (treeCode fixLit 288) 288 := by
  obtain ⟨tl, hy, ht⟩ := gen_huffman_codes_ok _ fixLit 288 15 lit_hold
    (fun x _ => by simp only [fixLit]; split <;> (try split) <;> (try split) <;> omega) (by omega) (by omega)
    (by decide) (by rw [lit_arr]; exact fixed_left.1) F (by omega) H
  refine ⟨tl, ?_, ht⟩
  simp only [«core:zlib/build_fixed_ltree», i32_lit]
  exact Yields.bind (fixed_lengths_ok F (by omega) H) hy

theorem fixed_dtree_ok (F : Nat) (hF : 650 ≤ F) (H : Mem → Prop) :
    ∃ dt, Yields F «core:zlib/build_fixed_dtree» dt H ∧ IntsHold dt (treeCode fixDist 30) 30 := by
  obtain ⟨dt, hy, ht⟩ := gen_huffman_codes_ok _ fixDist 30 15 dist_hold (fun _ _ => by simp [fixDist])
    (by omega) (by omega) (by decide) (by decide +kernel) F (by omega) H
  refine ⟨dt, ?_, ht⟩
  simp only [«core:zlib/build_fixed_dtree», i32_lit]
  exact Yields.bind (fixed_lengths_ok F (by omega) H) hy

theorem fixed_token {W : Nat} {t : Lz77.Token} (h : FixedOk W t) :
    TokenOk (lensArr fixLit 288) (lensArr fixDist 30) W t ∧
      tokenBits (lensArr fixLit 288) (lensArr fixDist 30) t = tokenBits fixedLitArr fixedDistArr t := by
  have ht := h.token
  rw [lit_arr]
  cases t with
  | lit b => exact ⟨ht, rfl⟩
  | copy len d =>
    obtain ⟨h1, h2, h3, h4, h5, hl, -⟩ := ht
    obtain ⟨hj, -⟩ := distance_row d h3 h4
    have hj30 : rowOf distanceRows d < 30 := distanceRows_cover.1 ▸ hj
    refine ⟨⟨h1, h2, h3, h4, h5, hl, by simpa [lensArr_size] using hj30, by rw [lensArr_get _ _ _ hj30]; simp [fixDist],
      by rw [lensArr_get _ _ _ hj30]; simp [fixDist, maxBits]⟩, ?_⟩
    simp only [tokenBits, dist_code_eq _ hj30]

theorem fixed_data {W : Nat} (ts : List Lz77.Token) (h : ∀ t ∈ ts, FixedOk W t) :
    blockData (lensArr fixLit 288) (lensArr fixDist 30) ts = blockData fixedLitArr fixedDistArr ts := by
  induction ts with
  | nil => simp [blockData, lit_arr]
  | cons t ts ih =>
    rw [blockData_cons, blockData_cons, (fixed_token (h t (by simp))).2, ih fun t ht => h t (by simp [ht])]

/-- The block header bits BFINAL and BTYPE, written as `write_bits` writes them. -/
theorem header_bits {β : Type} (w : BW) (bs : List Bool) (h : Holds w bs) (hs : bs.length + 3 < 2 ^ 30) (F : Nat)
    (hF : 4 < F) (H : Mem → Prop) (btype : Nat) (hb : btype < 4) (k : Unit × BW → M β) (R : β → Prop)
    (hk : ∀ w', Holds w' (bs ++ true :: lsbBits btype 2) → ∃ b, R b ∧ Yields F (k ((), w')) b H) :
    ∃ b, R b ∧ Yields F («core:zlib/core:zlib/BitWriter::write_bits» w (UInt32.ofNat 1) (Int32.ofNat 1) >>= fun x =>
      «core:zlib/core:zlib/BitWriter::write_bits» x.snd (UInt32.ofNat btype) (Int32.ofNat 2) >>= k) b H := by
  obtain ⟨w1, hy1, hw1⟩ := write_bits_ok F hF w bs h 1 1 (by decide) (by decide) (by omega)
  obtain ⟨w2, hy2, hw2⟩ := write_bits_ok F hF w1 _ hw1 btype 2 (by omega) (by decide)
    (by simp [lsbBits_length]; omega)
  obtain ⟨b, hb', hk'⟩ := hk w2 (by simpa [lsbBits] using hw2)
  exact ⟨b, hb', Yields.bind (hy1.mono fun _ _ => trivial) (Yields.bind (hy2.mono fun _ _ => trivial) hk')⟩

open TranslatedTokens (pack) in
/-- `write_fixed_block` writes a final fixed block of the tokens (`fixedBlock`). -/
theorem write_fixed_block_ok (w : BW) (bs : List Bool) (hw : Holds w bs) (tl : TranslatedTokens.Ints)
    (ts : List Lz77.Token) (htl : TranslatedTokens.IntsHold tl (ts.map pack)) (lt dt : Ints)
    (hlt : IntsHold lt (treeCode fixLit 288) 288) (hdt : IntsHold dt (treeCode fixDist 30) 30) (W : Nat)
    (hok : ∀ t ∈ ts, FixedOk W t) (hbits : bs.length + (fixedBlock true ts).length < 2 ^ 30)
    (hn : ts.length < 2 ^ 28) (F : Nat) (hF : ts.length + 5 < F) (H : Mem → Prop) :
    ∃ w', Yields F («core:zlib/write_fixed_block» w tl (Int32.ofNat ts.length) lt dt ⟨lenTab, 256⟩ ⟨distTab, 512⟩)
      ((), w') H ∧ Holds w' (bs ++ fixedBlock true ts) := by
  suffices hs : ∃ r : Unit × BW, Holds r.2 (bs ++ fixedBlock true ts) ∧
      Yields F («core:zlib/write_fixed_block» w tl (Int32.ofNat ts.length) lt dt ⟨lenTab, 256⟩ ⟨distTab, 512⟩) r H by
    obtain ⟨⟨_, w'⟩, hr, hy⟩ := hs
    exact ⟨w', hy, hr⟩
  have hlen : (fixedBlock true ts).length = 3 + (blockData fixedLitArr fixedDistArr ts).length := by
    simp [fixedBlock, lsbBits_length]; omega
  simp only [«core:zlib/write_fixed_block», i32_lit, u32_lit]
  refine header_bits w bs hw (by omega) F (by omega) H 1 (by decide) _ _ fun w2 hw2 => ?_
  obtain ⟨w3, hy, hw3⟩ := write_tokens_ok w2 _ hw2 tl ts htl lt dt fixLit fixDist 288 30 W hlt hdt
    (fun t ht => (fixed_token (hok t ht)).1) (by rw [lit_arr]; exact fixed_lit_code 256 (by decide))
    (by rw [fixed_data ts hok]; simp only [List.length_append, List.length_cons, lsbBits_length] at hlen ⊢; omega)
    hn F hF H
  refine ⟨((), w3), ?_, Yields.bind hy (Yields.pure _ _ _)⟩
  rw [fixed_data ts hok] at hw3
  simpa [fixedBlock] using hw3

/-- info: 'TranslatedFixedBlock.write_fixed_block_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms write_fixed_block_ok
/-- info: 'TranslatedFixedBlock.fixed_ltree_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms fixed_ltree_ok
/-- info: 'TranslatedFixedBlock.fixed_dtree_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms fixed_dtree_ok

end TranslatedFixedBlock
