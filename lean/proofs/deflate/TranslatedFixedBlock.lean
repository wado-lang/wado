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
theorem fixed_lit_lengths_run (mem : Mem) (F : Nat) :
    «core:deflate/FIXED_LIT_LENGTHS» mem (F + 300) = .ok (⟨fixLitTab, 288⟩, mem) := by
  rfl

theorem lit_arr : lensArr fixLit 288 = fixedLitArr := by decide +kernel

/-- The encoder's fixed distance code: 30 symbols of 5 bits, which the spec's
32 extend without moving a code. -/
def fixDist (_ : Nat) : Nat := 5

theorem dist_code_eq (s : Nat) (h : s < 30) : codeBits (lensArr fixDist 30) s = codeBits fixedDistArr s := by
  revert s; decide +kernel

theorem fixed_lit_lengths_ok (F : Nat) (hF : 300 ≤ F) (H : Mem → Prop) :
    Returns F «core:deflate/FIXED_LIT_LENGTHS» ⟨fixLitTab, 288⟩ H := by
  obtain ⟨G, rfl⟩ : ∃ G, F = G + 300 := ⟨F - 300, by omega⟩
  exact fun mem _ => fixed_lit_lengths_run mem G

theorem fixed_dist_lengths_ok (F : Nat) (hF : 300 ≤ F) (H : Mem → Prop) :
    Returns F «core:deflate/FIXED_DIST_LENGTHS» ⟨fixDistTab, 30⟩ H := by
  obtain ⟨G, rfl⟩ : ∃ G, F = G + 300 := ⟨F - 300, by omega⟩
  exact fun _ _ => rfl

theorem lit_hold : LensHold ⟨fixLitTab, 288⟩ fixLit 288 :=
  ⟨rfl, by simp [fixLitTab], by decide, fun x hx => by
    rw [getElem!_pos _ x (by simpa [fixLitTab] using hx)]; simp [fixLitTab]⟩

theorem dist_hold : LensHold ⟨fixDistTab, 30⟩ fixDist 30 :=
  ⟨rfl, by simp [fixDistTab], by decide, fun x hx => by
    rw [getElem!_pos _ x (by simpa [fixDistTab] using hx)]
    simp only [fixDistTab, List.map_replicate, List.getElem_toArray, List.getElem_replicate, fixDist]⟩

theorem fixed_ltree_ok (F : Nat) (hF : 650 ≤ F) (H : Mem → Prop) :
    ∃ tl, Returns F «core:deflate/FIXED_LIT_TREE» tl H ∧ IntsHold tl (treeCode fixLit 288) 288 := by
  obtain ⟨tl, hy, ht⟩ := gen_huffman_codes_ok _ fixLit 288 15 lit_hold
    (fun x _ => by simp only [fixLit]; split <;> (try split) <;> (try split) <;> omega) (by omega) (by omega)
    (by decide) (by rw [lit_arr]; exact fixed_left.1) F (by omega) H
  refine ⟨tl, ?_, ht⟩
  simp only [«core:deflate/FIXED_LIT_TREE», «core:deflate/$init$FIXED_LIT_TREE», i32_lit]
  exact Returns.bind (fixed_lit_lengths_ok F (by omega) H) hy

theorem fixed_dtree_ok (F : Nat) (hF : 650 ≤ F) (H : Mem → Prop) :
    ∃ dt, Returns F «core:deflate/FIXED_DIST_TREE» dt H ∧ IntsHold dt (treeCode fixDist 30) 30 := by
  obtain ⟨dt, hy, ht⟩ := gen_huffman_codes_ok _ fixDist 30 15 dist_hold (fun _ _ => by simp [fixDist])
    (by omega) (by omega) (by decide) (by decide +kernel) F (by omega) H
  refine ⟨dt, ?_, ht⟩
  simp only [«core:deflate/FIXED_DIST_TREE», «core:deflate/$init$FIXED_DIST_TREE», i32_lit]
  exact Returns.bind (fixed_dist_lengths_ok F (by omega) H) hy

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
theorem header_bits {β : Type} (w : BW) (bs : List Bool) (h : Holds w bs) (hs : bs.length + 3 < 2 ^ 31) (F : Nat)
    (hF : 4 < F) (H : Mem → Prop) (final : Bool) (btype : Nat) (hb : btype < 4) (k : Unit × BW → M β) (R : β → Prop)
    (hk : ∀ w', Holds w' (bs ++ final :: lsbBits btype 2) → ∃ b, R b ∧ Returns F (k ((), w')) b H) :
    ∃ b, R b ∧ Returns F («core:deflate/core:deflate/BitWriter::write_bits» w (UInt32.ofNat final.toNat)
        (Int32.ofNat 1) >>= fun x =>
      «core:deflate/core:deflate/BitWriter::write_bits» x.snd (UInt32.ofNat btype) (Int32.ofNat 2) >>= k) b H := by
  obtain ⟨w1, hy1, hw1⟩ := write_bits_ok F hF w bs h final.toNat 1 (by cases final <;> decide) (by decide) (by omega)
  obtain ⟨w2, hy2, hw2⟩ := write_bits_ok F hF w1 _ hw1 btype 2 (by omega) (by decide)
    (by simp [lsbBits_length]; omega)
  obtain ⟨b, hb', hk'⟩ := hk w2 (by cases final <;> simpa [lsbBits] using hw2)
  exact ⟨b, hb', Returns.bind (hy1.mono fun _ _ => trivial) (Returns.bind (hy2.mono fun _ _ => trivial) hk')⟩

open TranslatedTokens (pack) in
/-- `write_fixed_block` writes a fixed block of the tokens (`fixedBlock`). -/
theorem write_fixed_block_ok (w : BW) (bs : List Bool) (hw : Holds w bs) (final : Bool) (tl : TranslatedTokens.Ints)
    (ts : List Lz77.Token) (htl : TranslatedTokens.IntsHold tl (ts.map pack)) (W : Nat)
    (hok : ∀ t ∈ ts, FixedOk W t) (hbits : bs.length + (fixedBlock final ts).length < 2 ^ 31)
    (hn : ts.length < 2 ^ 28) (F : Nat) (hF : ts.length + 1024 < F) (H : Mem → Prop) :
    ∃ w', Returns F («core:deflate/write_fixed_block» w final tl (Int32.ofNat ts.length)) ((), w') H ∧
      Holds w' (bs ++ fixedBlock final ts) := by
  suffices hs : ∃ r : Unit × BW, Holds r.2 (bs ++ fixedBlock final ts) ∧
      Returns F («core:deflate/write_fixed_block» w final tl (Int32.ofNat ts.length)) r H by
    obtain ⟨⟨_, w'⟩, hr, hy⟩ := hs
    exact ⟨w', hy, hr⟩
  have hlen : (fixedBlock final ts).length = 3 + (blockData fixedLitArr fixedDistArr ts).length := by
    simp [fixedBlock, lsbBits_length]; omega
  simp only [«core:deflate/write_fixed_block», i32_lit, u32_lit, bool_u32]
  refine header_bits w bs hw (by omega) F (by omega) H final 1 (by decide) _ _ fun w2 hw2 => ?_
  obtain ⟨lt, hylt, hlt⟩ := fixed_ltree_ok F (by omega) _
  obtain ⟨dt, hydt, hdt⟩ := fixed_dtree_ok F (by omega) _
  refine bind_ex hylt (bind_ex hydt ?_)
  refine bind_ex (length_codes_ok F (by omega) _) (bind_ex (dist_codes_ok F (by omega) _) ?_)
  obtain ⟨w3, hy, hw3⟩ := write_tokens_ok w2 _ hw2 tl ts htl lt dt fixLit fixDist 288 30 W hlt hdt
    (fun t ht => (fixed_token (hok t ht)).1) (by rw [lit_arr]; exact fixed_lit_code 256 (by decide))
    (by rw [fixed_data ts hok]; simp only [List.length_append, List.length_cons, lsbBits_length] at hlen ⊢; omega)
    hn F (by omega) H
  refine ⟨((), w3), ?_, Returns.bind hy (Returns.pure _ _ _)⟩
  rw [fixed_data ts hok] at hw3
  simpa [fixedBlock] using hw3

end TranslatedFixedBlock
