import TranslatedBlockFreqs
import TranslatedStored
import Zlib.ContainerWrite

open Wado Translated Zlib Canonical Encode BlockWrite TranslatedStep TranslatedMatcher TranslatedHuffmanTree
  TranslatedHuffmanCodes TranslatedCodeTables TranslatedBitWriter TranslatedWriteTokens TranslatedDynamicPlan
  TranslatedDynamicBlock TranslatedBlockFreqs TranslatedGzipWrite TranslatedStored TranslatedFixedBlock

/-!
# `deflate_lowered` past its LZ77 pass writes blocks that inflate to its input

Past the LZ77 pass, `deflate_lowered` writes the input as stored blocks, one
fixed block or one dynamic block, whichever it counts as smallest. Each of the
three is a stream `inflate_stream` reads back to the input.
-/

namespace TranslatedDeflateBlock

/-- Tokens that each cover at least a byte are no more than the bytes. -/
theorem explains_length {x : List UInt8} {p : Nat} {ts : List Lz77.Token} (h : Lz77.Explains x p ts)
    (hok : ∀ t ∈ ts, FixedOk 32768 t) : ts.length + p ≤ x.length := by
  induction h with
  | done => simp
  | lit hp _ ih =>
    have := ih fun t ht => hok t (List.mem_cons_of_mem _ ht)
    simp only [List.length_cons]; omega
  | copy _ _ hlen _ _ ih =>
    have := ih fun t ht => hok t (List.mem_cons_of_mem _ ht)
    have h3 := (hok _ List.mem_cons_self).1
    simp only [List.length_cons]; omega

theorem explains_ne {x : List UInt8} {ts : List Lz77.Token} (h : Lz77.Explains x 0 ts) (hx : x ≠ []) : ts ≠ [] := by
  rintro rfl
  generalize hp : (0 : Nat) = p at h
  cases h
  exact hx (List.eq_nil_of_length_eq_zero hp.symm)

theorem flatMap_length_le {α β : Type} (f : α → List β) (k : Nat) :
    ∀ l : List α, (∀ a ∈ l, (f a).length ≤ k) → (l.flatMap f).length ≤ k * l.length
  | [], _ => by simp
  | a :: l, h => by
    have := flatMap_length_le f k l fun b hb => h b (List.mem_cons_of_mem _ hb)
    have := h a List.mem_cons_self
    simp only [List.flatMap_cons, List.length_append, List.length_cons, Nat.mul_succ]; omega

theorem codeBits_length (lengths : Array Nat) (s : Nat) (h : HasCode lengths s) :
    (codeBits lengths s).length ≤ 15 := by
  have := h.2.2
  simp only [codeBits, msbBits_length, maxBits] at *; omega

/-- A token writes at most 56 bits: two codes of at most 15 and two extras of at most 13. -/
theorem tokenBits_length (litL distL : Array Nat) (w : Nat) (t : Lz77.Token) (h : TokenOk litL distL w t) :
    (tokenBits litL distL t).length ≤ 56 := by
  cases t with
  | lit b => exact Nat.le_trans (codeBits_length _ _ h) (by omega)
  | copy len dist =>
    obtain ⟨hl3, hl258, hd1, hd32, -, hcl, hcd⟩ := h
    obtain ⟨hrl, -⟩ := length_row len hl3 hl258
    obtain ⟨hrd, -⟩ := distance_row dist hd1 hd32
    have hlr := length_rows_facts _ (List.getElem_mem hrl)
    have hdr := distance_rows_facts _ (List.getElem_mem hrd)
    rw [← rowAt_eq _ _ hrl] at hlr
    rw [← rowAt_eq _ _ hrd] at hdr
    have := codeBits_length _ _ hcl
    have := codeBits_length _ _ hcd
    simp only [tokenBits, List.length_append, lsbBits_length]; omega

/-- A literal takes at most 15 bits and a copy, of at least 3 bytes, at most
56, so the tokens explaining `x` from `p` take at most 19 bits a byte. -/
theorem tokensBits_length (litL distL : Array Nat) (w : Nat) {x : List UInt8} {p : Nat} {ts : List Lz77.Token}
    (hx : Lz77.Explains x p ts) (h : ∀ t ∈ ts, TokenOk litL distL w t) :
    (ts.flatMap (tokenBits litL distL)).length + 19 * p ≤ 19 * x.length := by
  induction hx with
  | done => simp
  | lit hp _ ih =>
    have := ih fun t ht => h t (List.mem_cons_of_mem _ ht)
    have := codeBits_length _ _ (h _ List.mem_cons_self)
    simp only [List.flatMap_cons, List.length_append, tokenBits] at this ⊢; omega
  | copy _ _ hlen _ _ ih =>
    have := ih fun t ht => h t (List.mem_cons_of_mem _ ht)
    have h0 := h _ List.mem_cons_self
    have := tokenBits_length litL distL w _ h0
    have := h0.1
    simp only [List.flatMap_cons, List.length_append] at this ⊢; omega

theorem blockData_length_input (litL distL : Array Nat) (w : Nat) {x : List UInt8} {ts : List Lz77.Token}
    (hx : Lz77.Explains x 0 ts) (h : ∀ t ∈ ts, TokenOk litL distL w t) (h256 : HasCode litL 256) :
    (blockData litL distL ts).length ≤ 19 * x.length + 15 := by
  have := tokensBits_length litL distL w hx h
  have := codeBits_length _ _ h256
  simp only [blockData, List.length_append]; omega

theorem opBits_length (clL : Array Nat) (o : LenOp) (h : HasCode clL o.sym) : (o.bits clL).length ≤ 22 := by
  have := codeBits_length _ _ h
  cases o <;> simp only [LenOp.bits, List.length_append, lsbBits_length, LenOp.sym] at this ⊢ <;> omega

/-- A header the decoder reads back is at most 7068 bits: three counts, 19
three-bit lengths and at most 318 instructions of at most 22 bits. -/
theorem dyn_bits_length (d : Dyn) (hd : d.Ok) : d.bits.length ≤ 7068 := by
  obtain ⟨-, h286, -, h32, -, hc19, -, -, hops, -⟩ := hd
  obtain ⟨hlen, hat⟩ := opsOk_at d.clL (d.hlit + d.hdist) d.ops #[] hops
  simp only [List.size_toArray, List.length_nil, Nat.zero_add] at hlen
  have hfl := flatMap_length_le (LenOp.bits d.clL) 22 d.ops fun o ho => by
    obtain ⟨i, hi, rfl⟩ := List.getElem_of_mem ho
    exact opBits_length _ _ (hat i hi).1
  simp only [Dyn.bits, List.length_append, lsbBits_length, flat3]; omega

/-- A counted token has codes among the header's lengths. -/
theorem dyn_token_ok (LL DL fL fD : Nat → Nat) (nl nd W : Nat)
    (hfitL : ∀ x, x < 286 → (0 < fL x ↔ 1 ≤ LL x) ∧ LL x ≤ 15) (hzL : ∀ x, nl ≤ x → x < 286 → LL x = 0)
    (hfitD : ∀ x, x < 30 → (0 < fD x → 1 ≤ DL x) ∧ DL x ≤ 15) (hzD : ∀ x, nd ≤ x → x < 30 → DL x = 0)
    (t : Lz77.Token) (ht : FreqOk fL fD W t) : TokenOk (lensArr LL nl) (lensArr DL nd) W t := by
  have hfL : ∀ x, x < 286 → (0 < fL x → 1 ≤ LL x) ∧ LL x ≤ 15 := fun x hx => ⟨(hfitL x hx).1.mp, (hfitL x hx).2⟩
  cases t with
  | lit b => exact hasCode_of LL fL nl 286 hfL hzL _ (by have := b.toNat_lt; omega) ht
  | copy len dist =>
    obtain ⟨h3, h258, h1d, h32k, hw, hfl, hfd⟩ := ht
    obtain ⟨hr, -⟩ := length_row len h3 h258
    obtain ⟨hq, -⟩ := distance_row dist h1d h32k
    rw [lengthRows_cover.1] at hr
    rw [distanceRows_cover.1] at hq
    exact ⟨h3, h258, h1d, h32k, hw, hasCode_of LL fL nl 286 hfL hzL _ (by omega) hfl,
      hasCode_of DL fD nd 30 hfitD hzD _ hq hfd⟩

/-- Tokens for a nonempty input send symbol 256 and at least one other. -/
theorem freqL_two (ts : List Lz77.Token) (hne : ts ≠ []) (hok : ∀ t ∈ ts, FixedOk 32768 t) :
    2 ≤ (TranslatedHuffmanLengths.usedTo (freqL ts) 286).length := by
  obtain ⟨t, ht⟩ := List.exists_mem_of_ne_nil ts hne
  have hf := freq_ok ts t ht (hok t ht)
  have h256 : 256 ∈ TranslatedHuffmanLengths.usedTo (freqL ts) 286 :=
    (TranslatedHuffmanLengths.mem_usedTo _ _ _).mpr ⟨by omega, by simp [freqL]⟩
  cases t with
  | lit b =>
    have hb := b.toNat_lt
    exact two_le_length ((TranslatedHuffmanLengths.mem_usedTo _ _ _).mpr ⟨by omega, hf⟩) h256 (by omega)
  | copy len dist =>
    obtain ⟨h3, h258, -, -, -, hfl, -⟩ := hf
    obtain ⟨hr, -⟩ := length_row len h3 h258
    rw [lengthRows_cover.1] at hr
    exact two_le_length ((TranslatedHuffmanLengths.mem_usedTo _ _ _).mpr ⟨by omega, hfl⟩) h256 (by omega)

theorem stored_tokens (x : List UInt8) : ((chunks x).map Block.stored).flatMap Block.tokens = x.map .lit := by
  conv => rhs; rw [← chunks_flatten x]
  simp only [List.flatMap, List.map_map, List.map_flatten]
  rfl

theorem reaches_bind2 {α γ β : Type} {F : Nat} {m : M α} {g : α → M γ} {k : γ → M β} {c : γ}
    {H P : Mem → Prop} {S : β → Mem → Prop} (h : Yields F (m >>= g) c H) (hH : ∀ mem, P mem → H mem)
    (h2 : Reaches F (k c) P S) : Reaches F (m >>= fun e => g e >>= k) P S := by
  rw [← bind_assoc]
  exact Reaches.bind_yields h hH h2

theorem reaches_ex {β : Type} {F : Nat} {m : M β} {P : Mem → Prop} {R : β → Prop}
    (h : ∃ b, R b ∧ Yields F m b (fun _ => True)) : Reaches F m P (fun b mem => P mem ∧ R b) := by
  obtain ⟨b, hb, hy⟩ := h
  exact fun mem hm => ⟨b, mem, hy mem trivial, hm, hb⟩

/-- `out` holds a stream of blocks, of at most 19 bits a byte of `x` and `2^13`
more, that each can be read back and whose tokens expand to `x`. -/
def Inflates (out : «core:prelude/list.wado/List<u8>») (x : List UInt8) : Prop :=
  ∃ bs, Filled out (packBits (stream 0 bs)) ∧ (stream 0 bs).length ≤ 19 * x.length + 2 ^ 13 ∧ bs ≠ [] ∧
    (∀ b ∈ bs, b.Ok 32768) ∧ Lz77.expand (bs.flatMap Block.tokens) = some x

theorem deflate_stored_inflates (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : TranslatedInflateZlib.Rep input (bytesOf x)) (hx : x.length < 2 ^ 27 - 2 ^ 15) (F : Nat)
    (hF : x.length / 65535 + 3 < F) (H : Mem → Prop) :
    ∃ b, Inflates b x ∧ Yields F («core:zlib/deflate_stored» input) b H := by
  obtain ⟨out, hyo, hfo⟩ := deflate_stored_ok input x hin (by omega) F hF H
  refine ⟨out, ⟨(chunks x).map .stored, ?_, ?_, by simpa using chunks_ne x, ?_, ?_⟩, hyo⟩
  · rw [stored_stream, Zlib.ContainerWrite.packBits_bytesBits]; exact hfo
  · have := storedBytes_length x
    rw [stored_stream, bytesBits_length]; omega
  · intro b hb
    obtain ⟨c, hc, rfl⟩ := List.mem_map.mp hb
    exact chunks_short x c hc
  · rw [stored_tokens, Lz77.expand, expandFrom_lits, List.nil_append]

open TranslatedTokens (pack) in
theorem deflate_lowered_block (mem : Mem) (F : Nat) (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : TranslatedInflateZlib.Rep input (bytesOf x)) (hx0 : x ≠ []) (hx : x.length < 2 ^ 26)
    (lowered : «core:linear/LinearArray<u8>») (level strategy : Int32) (h0 : level ≠ 0) (h4 : strategy ≠ 4)
    (config : TranslatedTokens.Config) (hcfg : ∀ H, Yields F («core:zlib/get_deflate_config» level) config H)
    (tl : TranslatedTokens.Ints) (ts : List Lz77.Token) (mem2 : Mem)
    (hlz : «core:zlib/lz77_tokens» lowered (Int32.ofNat x.length) strategy config mem F = .ok (tl, mem2))
    (htl : TranslatedTokens.IntsHold tl (ts.map pack)) (hex : TranslatedTokens.Explained x ts) (hF : 10 ^ 8 < F) :
    ∃ out, «core:zlib/deflate_lowered$unchecked» input lowered level strategy mem F = .ok (out, mem2) ∧
      Inflates out x := by
  have hsz := bytesOf_size x
  have hu := hin.hu
  rw [hsz] at hu
  suffices hs : Reaches F («core:zlib/deflate_lowered$unchecked» input lowered level strategy) (· = mem)
      (fun out m => m = mem2 ∧ Inflates out x) by
    obtain ⟨out, m, e, rfl, h⟩ := hs mem rfl
    exact ⟨out, e, h⟩
  have hl0 : (level == Int32.ofNat 0) = false := by simpa using h0
  have hs4 : (strategy == Int32.ofNat 4) = false := by simpa using h4
  simp only [«core:zlib/deflate_lowered$unchecked», i32_lit, hl0, hs4, Bool.false_eq_true, ↓reduceIte,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, pure_bind,
    i32_beq x.length 0 (by omega) (by omega), show x.length ≠ 0 from fun h => hx0 (List.eq_nil_of_length_eq_zero h),
    decide_false]
  refine Reaches.bind_yields (hcfg _) (fun _ _ => trivial) ?_
  refine reaches_bind2 (length_codes_ok F (by omega) _) (fun _ _ => trivial) ?_
  refine reaches_bind2 (dist_codes_ok F (by omega) _) (fun _ _ => trivial) ?_
  refine Reaches.bind_runs (a := tl) (Q := (· = mem2)) (fun m hm => ⟨mem2, hm ▸ hlz, rfl⟩) ?_
  apply reaches_ex (P := (· = mem2)) (R := (Inflates · x))
  have hok := hex.2
  have hne := explains_ne hex.1 hx0
  have hn := explains_length hex.1 hok
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<i32>::len», htl.used, List.length_map, pure_bind]
  obtain ⟨lf, df, hyc, hlf, hdf⟩ := count_block_freqs_ok tl ts htl hok (by omega) F (by omega) (fun _ => True)
  refine bind_ex hyc ?_
  refine bind_ex (fixed_lengths_ok F (by omega) _) ?_
  obtain ⟨v, hv⟩ := encoded_data_bits_ok lf df _ _ _ _ fixLit fixDist 288 hlf hdf lit_hold (by omega) dist_hold F (by omega) _
  refine bind_ex hv ?_
  obtain ⟨p, df', hyp, ⟨d, LL, DL, BL, hpf⟩, -⟩ := plan_dynamic_block_ok lf df (freqL ts) (freqD ts) hlf hdf
    (fun x _ => by have := freqL_le ts x; omega) (fun x _ => by have := freqD_le ts x; omega)
    (by simp [freqL]) (freqL_two ts hne hok) F (by omega) _
  refine bind_ex hyp ?_
  simp only [«core:zlib/stored_bits», «core:zlib/STORED_MAX», i32_lit, pure_bind,
    i32_div x.length 65535 (by omega) (by omega) (by omega)]
  obtain ⟨w0, hy0, hw0⟩ := new_ok F
  refine bind_ex hy0 ?_
  have hstored := deflate_stored_inflates input x hin (by omega) F (by omega) (fun _ => True)
  have hd := hpf.1
  have hlitA := hpf.2.1
  have hdistA := hpf.2.2.1
  have h256d : HasCode d.litL 256 := hd.2.2.2.2.2.2.2.2.2.1
  have htokd : ∀ t ∈ ts, TokenOk d.litL d.distL 32768 t := fun t ht => by
    rw [hlitA, hdistA]
    exact dyn_token_ok LL DL _ _ d.hlit d.hdist 32768 hpf.2.2.2.2.1 hpf.2.2.2.2.2.1 hpf.2.2.2.2.2.2.1
      hpf.2.2.2.2.2.2.2.1 t (freq_ok ts t ht (hok t ht))
  have hdl := blockData_length_input _ _ 32768 hex.1 htokd h256d
  have hdb := dyn_bits_length d hd
  have hfl := blockData_length_input _ _ 32768 hex.1 (fun t ht => FixedOk.token (hok t ht))
    (fixed_lit_code 256 (by decide))
  have hfixed : ∃ b, Inflates b x ∧
      Yields F (do
        let lt ← «core:zlib/build_fixed_ltree»
        let dt ← «core:zlib/build_fixed_dtree»
        let r ← «core:zlib/write_fixed_block» w0 tl (Int32.ofNat ts.length) lt dt ⟨lenTab, Int32.ofNat 256⟩
          ⟨distTab, Int32.ofNat 512⟩
        let r ← «core:zlib/core:zlib/BitWriter::flush» r.snd
        pure r.snd.output) b (fun _ => True) := by
      obtain ⟨lt, hylt, hlt⟩ := fixed_ltree_ok F (by omega) _
      obtain ⟨dt, hydt, hdt⟩ := fixed_dtree_ok F (by omega) _
      refine bind_ex hylt (bind_ex hydt ?_)
      obtain ⟨w1, hyw, hw1⟩ := write_fixed_block_ok w0 [] hw0 tl ts htl lt dt hlt hdt 32768 hok
        (by simp only [fixedBlock, List.length_nil, List.length_cons, List.length_append, lsbBits_length]; omega)
        (by omega) F (by omega) _
      refine bind_ex hyw ?_
      obtain ⟨w2, hyf, -, -, hfill⟩ := flush_ok F (by omega) w1 _ hw1
        (by simp only [fixedBlock, List.nil_append, List.length_cons, List.length_append, lsbBits_length]; omega)
      refine bind_ex hyf ?_
      exact ⟨_, ⟨[.fixed ts], by simpa [stream, Block.bits] using hfill,
        by simp [stream, Block.bits, fixedBlock, lsbBits_length]; omega, by simp, by simpa [Block.Ok] using hok,
        by simpa [Block.tokens] using Lz77.expand_of_explains x ts hex.1⟩, Yields.pure _ _ _⟩
  have hdyn : ∃ b, Inflates b x ∧
      Yields F (do
        let r ← «core:zlib/write_dynamic_block» w0 tl (Int32.ofNat ts.length) p ⟨lenTab, Int32.ofNat 256⟩
          ⟨distTab, Int32.ofNat 512⟩
        let r ← «core:zlib/core:zlib/BitWriter::flush» r.snd
        pure r.snd.output) b (fun _ => True) := by
      obtain ⟨w1, hyw, hw1⟩ := write_dynamic_block_ok w0 [] hw0 tl ts htl p (freqL ts) (freqD ts) d LL DL BL hpf
        32768 (fun t ht => freq_ok ts t ht (hok t ht))
        (by simp only [dynamicBlock, List.length_nil, List.length_cons, List.length_append, lsbBits_length]; omega)
        (by omega) F (by omega) _
      refine bind_ex hyw ?_
      obtain ⟨w2, hyf, -, -, hfill⟩ := flush_ok F (by omega) w1 _ hw1
        (by simp only [dynamicBlock, List.nil_append, List.length_cons, List.length_append, lsbBits_length]; omega)
      refine bind_ex hyf ?_
      exact ⟨_, ⟨[.dynamic d ts], by simpa [stream, Block.bits] using hfill,
        by simp [stream, Block.bits, dynamicBlock, lsbBits_length]; omega, by simp,
        by simpa [Block.Ok] using ⟨hd, htokd⟩,
        by simpa [Block.tokens] using Lz77.expand_of_explains x ts hex.1⟩, Yields.pure _ _ _⟩
  simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte, bind_pure]
  split <;> (try split) <;> (try split)
  all_goals first | with_reducible exact hstored | with_reducible exact hfixed | with_reducible exact hdyn

/-- info: 'TranslatedDeflateBlock.tokensBits_length' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms tokensBits_length

/-- info: 'TranslatedDeflateBlock.blockData_length_input' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms blockData_length_input

/-- info: 'TranslatedDeflateBlock.deflate_stored_inflates' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms deflate_stored_inflates

/-- info: 'TranslatedDeflateBlock.deflate_lowered_block' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms deflate_lowered_block

end TranslatedDeflateBlock
