import TranslatedDeflateBlock
import TranslatedLz77

open Wado Translated Zlib Canonical Encode BlockWrite TranslatedStep TranslatedMatcher TranslatedTokens TranslatedBitWriter
  TranslatedHuffmanCodes TranslatedCodeTables TranslatedWriteTokens TranslatedFixedBlock TranslatedDeflateBlock
  TranslatedLz77

/-!
# `huffman_lowered` writes a fixed block that inflates to its input
-/

namespace TranslatedHuffmanLowered

/-- Entry `k` of a byte list that holds `d`. -/
theorem rep_get (l : «core:prelude/list.wado/List<u8>») (d : ByteArray) (h : TranslatedInflateZlib.Rep l d)
    (k : Nat) (hk : k < d.size) (F : Nat) (H : Mem → Prop) :
    Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      l (Int32.ofNat k)) d[k]! H := by
  have hs := h.hsz
  have hz := h.h30
  simp (disch := omega) only [
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», h.hu, i32_lit, i32_lt, i32_le,
    Nat.zero_le, hk, decide_true, Bool.and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    pure_bind, Builtin.array_get_value, Int32.toInt_ofNat_of_lt, Int.toNat_natCast,
    Nat.not_lt_zero, getElem?_pos l.repr k (by omega), ← h.hd k hk, getElem!_pos l.repr k (by omega)]
  exact Yields.pure _ _ _

theorem input_bytesOf (x : List UInt8) : input (bytesOf x) x.length = x := by
  apply List.ext_getElem (by rw [input_length])
  intro i h1 h2
  rw [input_get _ _ _ h1]
  rw [getElem!_pos (bytesOf x) i (by rw [bytesOf_size]; exact h2)]
  simp [bytesOf, ByteArray.getElem_eq_getElem_data]

/-- The end-of-block code in the fixed literal tree, then `flush`: the bytes of
the bits so far and that code. -/
theorem end_block {β : Type} (lt : Ints) (hlt : TranslatedHuffmanTree.IntsHold lt (treeCode fixLit 288) 288)
    (w : BW) (bs : List Bool) (hw : Holds w bs) (hs : bs.length + 15 < 2 ^ 30) (F : Nat) (hF : 2 ^ 28 < F)
    (Pre : Mem → Prop) (Q : β → Mem → Prop) (k : Unit × BW → M β)
    (hk : ∀ w', TranslatedGzipWrite.Filled w'.output (packBits (bs ++ codeBits (lensArr fixLit 288) 256)) →
      Reaches F (k ((), w')) Pre Q) :
    Reaches F
      («core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
        lt (Int32.ofNat 256) >>= fun c => «core:zlib/core:zlib/BitWriter::write_code» w c >>= fun r =>
          «core:zlib/core:zlib/BitWriter::flush» r.snd >>= k) Pre Q := by
  have hc256 : HasCode (lensArr fixLit 288) 256 := by rw [lit_arr]; exact fixed_lit_code 256 (by decide)
  have h256 := codeBits_length _ _ hc256
  obtain ⟨⟨_, w3⟩, hw3, hy3⟩ := tree_code lt fixLit 288 256 hlt hc256 w _ hw
    (by rw [List.length_append]; omega) F (by omega) (fun _ => True) pure
    (fun r => Holds r.2 (bs ++ codeBits (lensArr fixLit 288) 256))
    (fun w' hw' => ⟨((), w'), hw', Yields.pure _ _ _⟩)
  simp only [bind_pure] at hy3
  refine reaches_bind2 hy3 (fun _ _ => trivial) ?_
  obtain ⟨w4, hy4, -, -, hfill⟩ := flush_ok F (by omega) w3 _ hw3 (by rw [List.length_append]; omega)
  exact Reaches.bind_yields hy4 (fun _ _ => trivial) (hk w4 hfill)

/-- A literal of the fixed code: byte `p` of the input, then its code in the
fixed literal tree. -/
theorem lit_emit {σ : Type} (input : «core:prelude/list.wado/List<u8>») (d : ByteArray)
    (hin : TranslatedInflateZlib.Rep input d) (lt : Ints)
    (hlt : TranslatedHuffmanTree.IntsHold lt (treeCode fixLit 288) 288)
    (w : BW) (bs : List Bool) (hw : Holds w bs) (p : Nat) (hp : p < d.size)
    (hs : bs.length + 15 < 2 ^ 30) (F : Nat) (hF : 4 < F) (k : BW → σ) (H : Mem → Prop) :
    ∃ w', Holds w' (bs ++ codeBits (lensArr fixLit 288) d[p]!.toNat) ∧ Yields F (do
        let b ← «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
          input (Int32.ofNat p)
        let c ← «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
          lt (Wado.cast b)
        let r ← «core:zlib/core:zlib/BitWriter::write_code» w c
        pure (Step.next (k r.snd))) (Step.next (k w')) H := by
  have hb := d[p]!.toNat_lt
  have hc : HasCode (lensArr fixLit 288) d[p]!.toNat := by rw [lit_arr]; exact fixed_lit_code _ (by omega)
  have := codeBits_length _ _ hc
  obtain ⟨b, ⟨w', rfl, hw'⟩, hy⟩ := tree_code lt fixLit 288 _ hlt hc w bs hw
    (by simp only [List.length_append]; omega) F hF H (fun r => pure (Step.next (k r.snd)))
    (fun b => ∃ w', b = Step.next (k w') ∧ Holds w' (bs ++ codeBits (lensArr fixLit 288) d[p]!.toNat))
    (fun w' hw' => ⟨_, ⟨w', rfl, hw'⟩, Yields.pure _ _ _⟩)
  refine ⟨w', hw', Yields.bind (rep_get input d hin p hp F H) ?_⟩
  rw [TranslatedInflateCopy.cast_u8_i32]
  exact hy

/-- `huffman_lowered`, which `Z_FIXED` takes, writes one final fixed block of
greedy matches that inflates to the input. -/
theorem huffman_lowered_ok {bs : List TranslatedAllocator.Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem)
    (F : Nat) (input : «core:prelude/list.wado/List<u8>») (x : List UInt8)
    (hin : TranslatedInflateZlib.Rep input (bytesOf x)) (hx : x.length < 2 ^ 22) (P : Nat)
    (h : TranslatedAllocator.Heap bs bins fr mem) (hb : (P, x.length + 16) ∈ mem.blocks)
    (hd : Wado.Holds P (padded (bytesOf x)) 0 (x.length + 16) mem)
    (hroom : fr + 2 * TranslatedAllocator.wide 131072 < 2 ^ 31) (hF : 2 ^ 28 < F) :
    ∃ out mem', «core:zlib/huffman_lowered$unchecked» input (TranslatedInflateZlib.linAt P (x.length + 16)) mem F =
        .ok (out, mem') ∧ Inflates out x ∧
      ∃ bs' bins' fr', TranslatedAllocator.Heap bs' bins' fr' mem' ∧ fr' < 2 ^ 31 := by
  have hu := hin.hu
  rw [bytesOf_size] at hu
  suffices hs : Reaches F («core:zlib/huffman_lowered$unchecked» input (TranslatedInflateZlib.linAt P (x.length + 16)))
      (· = mem) (fun out m => Inflates out x ∧ ∃ bs' bins' fr', TranslatedAllocator.Heap bs' bins' fr' m ∧
        fr' < 2 ^ 31) by
    obtain ⟨out, m, e, hi⟩ := hs mem rfl
    exact ⟨out, m, e, hi⟩
  simp only [«core:zlib/huffman_lowered$unchecked», «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len»,
    hu, pure_bind, i32_lit, u32_lit]
  obtain ⟨lt, hylt, hlt⟩ := fixed_ltree_ok F (by omega) (fun _ => True)
  refine Reaches.bind_yields hylt (fun _ _ => trivial) ?_
  obtain ⟨dt, hydt, hdt⟩ := fixed_dtree_ok F (by omega) (fun _ => True)
  refine Reaches.bind_yields hydt (fun _ _ => trivial) ?_
  refine reaches_bind2 (length_codes_ok F (by omega) _) (fun _ _ => trivial) ?_
  refine reaches_bind2 (dist_codes_ok F (by omega) _) (fun _ _ => trivial) ?_
  obtain ⟨w0, hy0, hw0⟩ := new_ok F
  refine Reaches.bind_yields hy0 (fun _ _ => trivial) ?_
  obtain ⟨w1, hy1, hw1⟩ := write_bits_ok F (by omega) w0 [] hw0 1 1 (by decide) (by decide) (by simp)
  refine Reaches.bind_yields hy1 (fun _ _ => trivial) ?_
  obtain ⟨w2, hy2, hw2⟩ := write_bits_ok F (by omega) w1 _ hw1 1 2 (by decide) (by decide)
    (by simp [lsbBits_length])
  refine Reaches.bind_yields hy2 (fun _ _ => trivial) ?_
  have hc256 : HasCode (lensArr fixLit 288) 256 := by rw [lit_arr]; exact fixed_lit_code 256 (by decide)
  have h256 := codeBits_length _ _ hc256
  by_cases hx0 : x = []
  · subst hx0
    obtain ⟨mem', bs', bins', hdrop, hh', -⟩ := TranslatedInflateZlib.drop_ok mem F P (0 + 16) h (Or.inl hb)
    simp only [List.length_nil, show (Int32.ofNat 0 == Int32.ofNat 0) = true from rfl, ↓reduceIte,
      Bool.not_false]
    refine end_block lt hlt w2 _ hw2 (by simp [lsbBits_length]) F hF _ _ _ fun w4 hfill => ?_
    refine Reaches.bind_runs (a := ()) (Q := (· = mem')) (fun m hm => ⟨mem', hm ▸ hdrop, rfl⟩) ?_
    refine fun m hm => ⟨_, m, rfl, ⟨[.fixed []], ?_, ?_, by simp, by simp [Block.Ok], rfl⟩,
      bs', bins', fr, hm ▸ hh', by omega⟩
    · simpa [stream, Block.bits, fixedBlock, blockData, lsbBits, lit_arr] using hfill
    · rw [lit_arr] at h256
      simp [stream, Block.bits, fixedBlock, blockData, lsbBits_length]; omega
  have hl0 : (Int32.ofNat x.length == Int32.ofNat 0) = false := by
    rw [i32_beq x.length 0 (by omega) (by omega)]; simpa using hx0
  simp only [hl0, Bool.false_eq_true, ↓reduceIte, «core:zlib/MAX_MATCH», pure_bind, i32_lit]
  let data := padded (bytesOf x)
  let L := x.length
  have hps : data.size = L + 16 := by simp only [data, L]; rw [padded_size, bytesOf_size]
  obtain ⟨m1, Qh, Qp, hof, -, hap, hmt, -⟩ := of_ok mem F (TranslatedInflateZlib.linAt P (x.length + 16))
    (Int32.ofNat x.length) P data h (by rw [hps]; exact hb) (by rw [hps]; exact hd) (by omega) hroom
  let m : Matcher :=
    { bytes := TranslatedInflateZlib.linAt P (x.length + 16), len := Int32.ofNat L
      head := TranslatedInflateNew.filledAt Qh 32768, prev := TranslatedInflateNew.filledAt Qp 32768 }
  refine Reaches.bind_runs (a := m) (Q := MT P Qh Qp data) (fun mem' e => ⟨m1, by subst e; exact hof, hmt⟩) ?_
  let xs := TranslatedTokens.input data L
  let tb := tokenBits (lensArr fixLit 288) (lensArr fixDist 30)
  let hdr := [] ++ lsbBits 1 1 ++ lsbBits 1 2
  let I : Nat → BW × Matcher × Int32 → Mem → Prop := fun n s mem => ∃ w ts p, s = (w, m, Int32.ofNat p) ∧
    Holds w (hdr ++ ts.flatMap tb) ∧ ts.length ≤ p ∧ p ≤ L ∧ Prefix xs p ts ∧ n = L - p ∧ MT P Qh Qp data mem
  let Q : Nat × (BW × Matcher × Int32) → Mem → Prop := fun r mem => ∃ ts, r.2.2.1 = m ∧
    Holds r.2.1 (hdr ++ ts.flatMap tb) ∧ Explained xs ts ∧ MT P Qh Qp data mem
  refine Reaches.bind ((loop_measure _ I Q F ?_ L (w2, m, Int32.ofNat 0) (by omega)).mono
    (fun mem hm => ⟨w2, [], 0, rfl, by simpa [hdr] using hw2, Nat.le_refl _, Nat.zero_le _, Prefix.nil _, rfl,
      hm⟩)
    (fun _ _ h => h)) ?_
  · intro n s
    refine reaches_of fun mem ⟨w, ts, p, hs, hw, htp, hpL, hpre, hn, hm⟩ => ?_
    subst hs hn
    have hxs : xs.length = L := input_length data L
    have htok : ∀ t ∈ ts, TokenOk (lensArr fixLit 288) (lensArr fixDist 30) 32768 t :=
      fun t ht => (fixed_token (hpre.1 t ht)).1
    have hfl := flatMap_length_le tb 56 ts fun t ht => tokenBits_length _ _ _ t (htok t ht)
    have hhdr : hdr.length = 3 := by simp [hdr, lsbBits_length]
    have hbits : (hdr ++ ts.flatMap tb).length ≤ 3 + 56 * p := by
      simp only [List.length_append, hhdr]
      have : 56 * ts.length ≤ 56 * p := Nat.mul_le_mul_left 56 htp
      omega
    by_cases hpL' : p < L
    · have hlit : Reaches F (do
          let b ← «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
            input (Int32.ofNat p)
          let c ← «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
            lt (Wado.cast b)
          let r ← «core:zlib/core:zlib/BitWriter::write_code» w c
          pure (Step.next (r.snd, m, Int32.ofNat (p + 1)))) (MT P Qh Qp data)
          (fun r mem => ∃ s', r = .next s' ∧ ∃ n', n' < L - p ∧ I n' s' mem) := by
        obtain ⟨w', hw', hy⟩ := lit_emit input (bytesOf x) hin lt hlt w _ hw p (by rw [bytesOf_size]; omega)
          (by omega) F (by omega) (fun w' => (w', m, Int32.ofNat (p + 1))) (fun _ => True)
        have hpre' := hpre.lit (by rw [hxs]; omega)
        have hget : xs[p]'(by rw [hxs]; omega) = (bytesOf x)[p]! := by
          rw [input_get]; simp only [data, padded, TranslatedAllocator.append_zeros_get!]
        rw [hget] at hpre'
        refine Reaches.of_yields hy (fun _ _ => trivial) fun mem' hm' => ⟨_, rfl, L - (p + 1), by omega, w',
          ts ++ [.lit (bytesOf x)[p]!], p + 1, rfl, ?_, by simp; omega, by omega, hpre', rfl, hm'⟩
        simpa [tb, tokenBits, List.flatMap_append] using hw'
      wado_step
      by_cases hp2 : p + 2 < x.length
      · simp only [hp2, decide_true, ↓reduceIte]
        refine (search_reaches m P Qh Qp data L p 0 128 258 F rfl rfl rfl rfl hap hps (by omega) hp2 (by omega)
          (by omega) (by omega) (by omega) (by omega) _ _ fun k bL bD hk hfound mem1 hm1 => ?_).mono
          (fun _ e => by subst e; exact hm) fun _ _ h => h
        have hbL := Found.le hfound (by omega)
        by_cases h3 : 3 ≤ bL
        · obtain ⟨-, hle, hd0, hd1, hd2, hdm⟩ := Found.back hfound (by omega)
          simp only [i32_le 3 bL (by omega) (by omega), h3, decide_true, ↓reduceIte, i32_add]
          have hok := (fixed_token (W := 32768) (t := .copy bL bD) ⟨h3, by omega, hd0, hd1, hd1⟩).1
          have := tokenBits_length _ _ _ _ hok
          obtain ⟨w', hy, hw'⟩ := write_match_ok w _ hw lt dt fixLit fixDist 288 30 32768 hlt hdt bL bD hok
            (by simp only [List.length_append]; omega) F (by omega) (fun _ => True)
          refine Reaches.bind_yields hy (fun _ _ => trivial) ?_
          refine Reaches.bind ((insert_run_reaches m P Qh Qp data L p bL F (Int32.ofNat k) rfl rfl rfl rfl hap hps
            (by omega) (by omega) hbL (by omega)).mono (fun _ e => by subst e; exact hm1) fun _ _ h => h) ?_
          intro r
          refine reaches_of fun mem2 ⟨er, hm2⟩ => ?_
          subst er
          have hpre' := hpre.copy h3 (by omega) hd0 hd1 hd2 (by rw [hxs]; omega) fun i hi => by
            simp only [xs, input_get]; rw [show p + i - bD = p - bD + i by omega, hdm i (by omega)]
          exact fun _ e => ⟨_, _, rfl, L - (p + bL), by omega, w', ts ++ [.copy bL bD], p + bL, rfl,
            by simpa [tb, List.flatMap_append] using hw', by simp; omega, by omega, hpre', rfl, by subst e; exact hm2⟩
        · simp only [i32_le 3 bL (by omega) (by omega), h3, decide_false, Bool.false_eq_true, ↓reduceIte]
          refine hlit.mono (fun _ e => by subst e; exact hm1) ?_
          rintro _ _ ⟨_, rfl, h⟩
          exact h
      · simp only [hp2, decide_false, Bool.false_eq_true, ↓reduceIte]
        refine hlit.mono (fun _ e => by subst e; exact hm) ?_
        rintro _ _ ⟨_, rfl, h⟩
        exact h
    · have hpe : p = L := by omega
      simp only [L] at hpe
      subst hpe
      wado_step
      exact fun _ e => ⟨_, _, rfl, ts, rfl, hw, Prefix.done (by rw [hxs]; exact hpre), by subst e; exact hm⟩
  rintro ⟨e, w', m', pos⟩
  refine reaches_of fun mem3 ⟨ts, hm', hw', hex, hmt'⟩ => ?_
  simp only at hm' hw'
  subst hm'
  obtain ⟨d1, d2, d3, -, -⟩ := hap
  obtain ⟨-, -, -, -, -, ⟨bs2, bins2, fr2, hh2, iP, iQh, iQp, ifr⟩, -⟩ := hmt'
  obtain ⟨m3, bs3, bins3, e3, hh3, hk3⟩ := TranslatedInflateZlib.drop_ok mem3 F P data.size hh2 (Or.inl iP)
  obtain ⟨m4, bs4, bins4, e4, hh4, hk4⟩ := TranslatedInflateZlib.drop_ok m3 F Qh (32768 * 4) hh3
    (Or.inl (hk3 _ iQh (by show Qh ≠ P; omega)))
  obtain ⟨m5, bs5, bins5, e5, hh5, -⟩ := TranslatedInflateZlib.drop_ok m4 F Qp (32768 * 4) hh4
    (Or.inl (hk4 _ (hk3 _ iQp (by show Qp ≠ P; omega)) (by show Qp ≠ Qh; omega)))
  have htok : ∀ t ∈ ts, TokenOk (lensArr fixLit 288) (lensArr fixDist 30) 32768 t :=
    fun t ht => (fixed_token (hex.2 t ht)).1
  have hfl := flatMap_length_le tb 56 ts fun t ht => tokenBits_length _ _ _ t (htok t ht)
  have htl : ts.length ≤ x.length := by
    have := explains_length hex.1 hex.2
    simp only [xs, input_length] at this; exact this
  have hhdr : hdr.length = 3 := by simp [hdr, lsbBits_length]
  refine end_block lt hlt w' _ hw' (by simp only [List.length_append, hhdr] at hfl ⊢; omega) F hF _ _ _
    fun w4 hfill => ?_
  intro m6 hm6
  subst hm6
  rw [hps] at e3
  simp only [m, Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  open TranslatedAllocator in
  rw [bind_ok _ _ _ _ _ _ e3, bind_ok _ _ _ _ _ _ e4, bind_ok _ _ _ _ _ _ e5]
  have hex' := hex.1
  simp only [xs, L, data, input_padded, input_bytesOf] at hex'
  have hst : stream 0 [.fixed ts] = hdr ++ ts.flatMap tb ++ codeBits (lensArr fixLit 288) 256 := by
    have hfd := fixed_data ts hex.2
    simp only [blockData] at hfd
    simp [stream, Block.bits, fixedBlock, blockData, hdr, lsbBits, tb, hfd]
  refine ⟨_, m5, rfl, ⟨[.fixed ts], by rw [hst]; exact hfill, ?_, by simp, by simpa [Block.Ok] using hex.2,
    by simpa [Block.tokens] using Lz77.expand_of_explains x ts hex'⟩, bs5, bins5, fr2, hh5, ifr⟩
  simp only [hst, List.length_append, hhdr] at hfl ⊢
  omega

/-- info: 'TranslatedHuffmanLowered.rep_get' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms rep_get

/-- info: 'TranslatedHuffmanLowered.end_block' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms end_block

/-- info: 'TranslatedHuffmanLowered.lit_emit' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms lit_emit

/-- info: 'TranslatedHuffmanLowered.huffman_lowered_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms huffman_lowered_ok

end TranslatedHuffmanLowered
