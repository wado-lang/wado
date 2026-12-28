import TranslatedInflateDecode

/-!
# Decoding a distance code that is not complete

Section 3.2.7 lets a distance code be empty, or hold one code of one bit.
`inflate_table` builds a one-bit root table for either, whose entries the
other bit, or both, mark invalid. `small_lookup` says what the table gives for
any bits, and that the spec's `Huffman.decode` reads no symbol where the table
gives the invalid entry; `ddecode_returns` and `dfast_decode` say the same of
the two decoders that read a distance table, complete or not.
-/

open Wado Translated Zlib Zlib.Canonical TranslatedInflateBits TranslatedInflateTable TranslatedInflateTableRun
  TranslatedInflateTablePre TranslatedInflateTableSort TranslatedInflateTableMain TranslatedInflateTableHuffman
  TranslatedInflateTableEdge

namespace TranslatedInflateDecode

/-- The words `inflate_table` leaves for a distance code: two invalid entries
with no length, the code's entry and an invalid one for one length-1 code, and
`tabOf`'s otherwise. -/
def distWords (R0 ts : Nat) (la : Array UInt16) (lo n : Nat) (wa0 : Array UInt16) : Nat → Option Nat :=
  if offOf (cntOf la lo n) 16 = 0 then fun j => if j = ts + 1 then some invalid else if j = ts then some invalid else none
  else if offOf (cntOf la lo n) 16 = 1 ∧ cntOf la lo n 1 = 1 then
    fun j => if j = ts + 1 then some invalid else tabOf 2 R0 ts la lo n wa0 j
  else tabOf 2 R0 ts la lo n wa0

/-- The root bits `inflate_table` returns for a distance code: one with no
length. -/
def distRoot (R0 : Nat) (c : Nat → Nat) : Nat := if offOf c 16 = 0 then 1 else rootOf R0 c

/-- Section 3.2.7's two distance codes that are not complete. -/
def Small (la : Array UInt16) (lo n : Nat) (wa0 : Array UInt16) : Prop :=
  n < 2 ^ 16 ∧ n ≤ 32 ∧ n ≤ wa0.size ∧
    (offOf (cntOf la lo n) 16 = 0 ∨ (offOf (cntOf la lo n) 16 = 1 ∧ cntOf la lo n 1 = 1))

/-- The distance code lengths `read_dynamic_tables` and `load_fixed_tables`
leave a table for. -/
def DistOk (R0 : Nat) (la : Array UInt16) (lo n : Nat) (wa0 : Array UInt16) : Prop :=
  Complete 2 R0 la lo n wa0 ∨ Small la lo n wa0

theorem DistOk.hsym {R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16} (h : DistOk R0 la lo n wa0) :
    n ≤ 32 := by
  rcases h with h | h
  · simpa using h.hsym
  · exact h.2.1

theorem Complete.dist {R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16}
    (h : Complete 2 R0 la lo n wa0) (ts : Nat) :
    distWords R0 ts la lo n wa0 = tabOf 2 R0 ts la lo n wa0 ∧
      distRoot R0 (cntOf la lo n) = rootOf R0 (cntOf la lo n) := by
  have hp := h.hpos
  have hno : ¬ (offOf (cntOf la lo n) 16 = 1 ∧ cntOf la lo n 1 = 1) := fun ⟨a, b⟩ => by
    have := (one_left _ a b).2; have := h.hzero; omega
  simp only [distWords, distRoot, show offOf (cntOf la lo n) 16 ≠ 0 by omega, hno, ↓reduceIte, and_self]

theorem Small.root {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16} (h : Small la lo n wa0) (R0 : Nat) :
    distRoot R0 (cntOf la lo n) = 1 := by
  rcases h.2.2.2 with h0 | ⟨hone, hc1⟩
  · simp only [distRoot, h0, ↓reduceIte]
  · simp only [distRoot, hone, Nat.one_ne_zero, ↓reduceIte]; exact (one_facts _ hone hc1).2.2.2 R0

theorem lsb_one (data : ByteArray) (pos : Nat) : lsb data pos 1 = bitAt data pos := by
  simp [lsb]

/-- What a table of one-bit codes gives for the bits `v`: the entry of the
symbol the spec reads from `v`'s first bit, or the invalid entry where the spec
reads none. -/
theorem small_lookup {R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16} (h : Small la lo n wa0)
    (t : Table) (Q ts v F : Nat) (H : Mem → Prop)
    (hH : ∀ mem, H mem → Words Q (distWords R0 ts la lo n wa0) mem) (hp : t.block.ptr = Int32.ofNat Q)
    (hv : v < 2 ^ 64) :
    (∃ s, s < n ∧ (lensOf la lo n)[s]! = 1 ∧
      (∀ (input out : ByteArray) (pos w : Nat), lsb input pos 1 = v % 2 → pos / 8 < input.size →
        (Huffman.ofLengths (lensOf la lo n)).decode ⟨input, w⟩ ⟨pos, out⟩ = .ok s ⟨pos + 1, out⟩) ∧
      Returns F («core:deflate/decode_entry» t (Int32.ofNat ts) (Int32.ofNat 1) (UInt64.ofNat v))
        (Int32.ofNat (decEnt 2 1 1 s), Int32.ofNat 1) H) ∨
    ((∀ (input out : ByteArray) (pos w x : Nat) (st : Zlib.State), lsb input pos 1 = v % 2 →
        (Huffman.ofLengths (lensOf la lo n)).decode ⟨input, w⟩ ⟨pos, out⟩ ≠ .ok x st) ∧
      Returns F («core:deflate/decode_entry» t (Int32.ofNat ts) (Int32.ofNat 1) (UInt64.ofNat v))
        (Int32.ofNat invalid, Int32.ofNat 1) H) := by
  obtain ⟨hn, h32, hw, h0 | ⟨hone, hc1⟩⟩ := h
  · refine .inr ⟨fun input out pos w x st _ => empty_decodes la lo n ((down_zero_iff _).2 h0) input out pos w x st,
      decode_entry_root t Q ts 1 v F _ H hH hp (by decide) hv 64 1 0 ?_ (.inr (by decide)) (by decide) (by decide)
        (by decide)⟩
    have : v % 2 ^ 1 < 2 := by simpa using Nat.mod_lt v (show 0 < 2 by decide)
    simp only [distWords, h0, ↓reduceIte]
    by_cases e : ts + v % 2 ^ 1 = ts + 1
    · simp only [e, ↓reduceIte, invalid]
    · simp only [show ts + v % 2 ^ 1 = ts by omega, ↓reduceIte, ite_self, invalid]
  · obtain ⟨s, hs, hLs, htab, hdec0, hdec1⟩ := one_decodes la lo n R0 ts wa0 hn hw hone hc1
    have hf : ∀ j, distWords R0 ts la lo n wa0 j = if j = ts + 1 then some invalid else tabOf 2 R0 ts la lo n wa0 j := by
      intro j; simp only [distWords, hone, hc1, Nat.one_ne_zero, and_self, ↓reduceIte]
    by_cases hb : v % 2 = 0
    · refine .inl ⟨s, hs, hLs, fun input out pos w hl hin => hdec0 input out pos w (by rw [← lsb_one, hl, hb]) hin, ?_⟩
      obtain ⟨ho, ho2, hval⟩ := symEnt_ok 2 s (by simp; omega)
      have := decode_entry_root t Q ts 1 v F _ H hH hp (by decide) hv _ 1 _
        (by rw [hf, show ts + v % 2 ^ 1 = ts by simpa using hb]; simpa using htab) ho ho2 (by decide) hval
      simpa [decEnt] using this
    · refine .inr ⟨fun input out pos w x st hl => hdec1 input out pos w x st (by rw [← lsb_one, hl]; omega), ?_⟩
      exact decode_entry_root t Q ts 1 v F _ H hH hp (by decide) hv 64 1 0
        (by rw [hf, show ts + v % 2 ^ 1 = ts + 1 by simp; omega]; simp only [↓reduceIte, invalid]) (.inr (by decide))
        (by decide) (by decide) (by decide)

/-- `inflate_fast`'s lookup from `m` bits of the buffer, at least 15: the
entry of the symbol the spec reads there, or the invalid entry where it reads
none. -/
theorem dfast_decode {R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16} (h : DistOk R0 la lo n wa0)
    (codes : Table) (data : ByteArray) (Q ts p m F w : Nat) (out : ByteArray) (H : Mem → Prop)
    (hH : ∀ mem, H mem → Words Q (distWords R0 ts la lo n wa0) mem) (hq : codes.block.ptr = Int32.ofNat Q)
    (hm : 15 ≤ m) (hm64 : m ≤ 64) (hin : p + m ≤ data.size * 8) :
    (∃ s, s < n ∧ 1 ≤ (lensOf la lo n)[s]! ∧ (lensOf la lo n)[s]! ≤ 15 ∧
      (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨p, out⟩ = .ok s ⟨p + (lensOf la lo n)[s]!, out⟩ ∧
      Returns F («core:deflate/decode_entry» codes (Int32.ofNat ts) (Int32.ofNat (distRoot R0 (cntOf la lo n)))
          (UInt64.ofNat (lsb data p m)))
        (Int32.ofNat (decEnt 2 (distRoot R0 (cntOf la lo n)) (lensOf la lo n)[s]! s),
          Int32.ofNat (lensOf la lo n)[s]!) H) ∨
    ((∀ x st, (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨p, out⟩ ≠ .ok x st) ∧
      Returns F («core:deflate/decode_entry» codes (Int32.ofNat ts) (Int32.ofNat (distRoot R0 (cntOf la lo n)))
          (UInt64.ofNat (lsb data p m)))
        (Int32.ofNat invalid, Int32.ofNat 1) H) := by
  have hv := lsb_lt_pow data p m 64 hm64
  rcases h with hc | hs
  · obtain ⟨hW, hR⟩ := hc.dist ts
    rw [hW] at hH
    rw [hR]
    obtain ⟨s, hs, hL1, hL15, -, hdec, hy⟩ := lookup_returns hc codes Q ts (lsb data p m) F H hH hq
    exact .inl ⟨s, hs, hL1, hL15, hdec data out p w (lsb_mod data p _ m (by omega)).symm (by omega), hy hv⟩
  · rw [hs.root R0]
    have h1 : lsb data p 1 = lsb data p m % 2 := by simpa using (lsb_mod data p 1 m (by omega)).symm
    rcases small_lookup hs codes Q ts (lsb data p m) F H hH hq hv with ⟨s, hsn, hL, hdec, hy⟩ | ⟨hno, hy⟩
    · refine .inl ⟨s, hsn, by omega, by omega, ?_, ?_⟩ <;> rw [hL]
      · exact hdec data out p w h1 (by omega)
      · exact hy
    · exact .inr ⟨fun x st => hno data out p w x st h1, hy⟩

/-- `decode` over a distance table, on a piece of the input from byte `a`:
where the spec reads a symbol, its entry and the cursor past its code; where
the spec reads none, an error or the invalid entry. -/
theorem ddecode_in_returns {R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16} (h : DistOk R0 la lo n wa0)
    (st : TranslatedInflateBits.State) (data : ByteArray) (input : Input) (P Q a ts pos b F w : Nat) (out : ByteArray)
    (H : Mem → Prop)
    (hH : ∀ mem, H mem → Holds P (data.extract a data.size) 0 (data.extract a data.size).size mem ∧
      Words Q (distWords R0 ts la lo n wa0) mem)
    (hp : input.block.ptr = Int32.ofNat P) (hq : st.codes.block.ptr = Int32.ofNat Q)
    (he : st.«end» = Int32.ofNat (data.size - a)) (hlo : 8 * a ≤ pos + b) (hf : FitsIn data a pos b) (hF : 8 < F) :
    ∃ r, Returns F («core:deflate/core:deflate/InflateState::decode» (seekIn st data a pos b) input (Int32.ofNat ts)
        (Int32.ofNat (distRoot R0 (cntOf la lo n)))) r H ∧
      (∀ s st', (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨pos, out⟩ = .ok s st' →
        r = (.Ok (Int32.ofNat (decEnt 2 (distRoot R0 (cntOf la lo n)) (lensOf la lo n)[s]! s)),
          seekIn st data a (pos + (lensOf la lo n)[s]!)
            (b + 8 * (((lensOf la lo n)[s]! - b + 7) / 8) - (lensOf la lo n)[s]!))) ∧
      ((∀ s st', (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨pos, out⟩ ≠ .ok s st') →
        r.1 = .Err .TruncatedDeflateData ∨ r.1 = .Ok (Int32.ofNat invalid)) ∧
      ∃ p c, r.2 = seekIn st data a p c := by
  rcases h with hc | hs
  · obtain ⟨hW, hR⟩ := hc.dist ts
    simp only [hW] at hH
    rw [hR]
    refine ⟨_, decode_in_returns hc st data input P Q a ts pos b F w out H hH hp hq he hlo hf hF, fun s st' hok => ?_,
      fun hno => ?_, ?_⟩
    · rw [hok]
    · cases hr : (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨pos, out⟩ with
      | ok s st' => exact absurd hr (hno s st')
      | error e _ => exact .inl rfl
    · split <;> exact ⟨_, _, rfl⟩
  rw [hs.root R0]
  have hHi := fun mem hm => (hH mem hm).1
  have hHw : ∀ mem, H mem → Words Q (distWords R0 ts la lo n wa0) mem := fun mem hm => (hH mem hm).2
  obtain ⟨hs31, ha, hw, hb⟩ := hf
  -- Every code is one bit, so the loop ends once the cursor holds a bit.
  have entry : ∀ m, FitsIn data a pos m → ∃ ent, Returns F («core:deflate/decode_entry» st.codes (Int32.ofNat ts) (Int32.ofNat 1)
      (UInt64.ofNat (lsb data pos m))) (Int32.ofNat ent, Int32.ofNat 1) H ∧
      ((∃ s, s < n ∧ (lensOf la lo n)[s]! = 1 ∧ ent = decEnt 2 1 1 s ∧ (1 ≤ m → pos / 8 < data.size →
        (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨pos, out⟩ = .ok s ⟨pos + 1, out⟩)) ∨
       (ent = invalid ∧ (1 ≤ m → ∀ x st', (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨pos, out⟩ ≠ .ok x st'))) := by
    intro m hfm
    have hl : 1 ≤ m → lsb data pos 1 = lsb data pos m % 2 := fun h1 => by
      simpa using (lsb_mod data pos 1 m h1).symm
    rcases small_lookup hs st.codes Q ts (lsb data pos m) F H hHw hq (lsb_lt_pow data pos m 64 hfm.2.2.2) with
      ⟨s, hsn, hL, hdec, hy⟩ | ⟨hno, hy⟩
    · exact ⟨_, hy, .inl ⟨s, hsn, hL, rfl, fun h1 hin => hdec data out pos w (hl h1) hin⟩⟩
    · exact ⟨_, hy, .inr ⟨rfl, fun h1 x st' => hno data out pos w x st' (hl h1)⟩⟩
  have pass := fun m ret (hfm : FitsIn data a pos m) (hm : b ≤ m) ent
      (hy : Returns F («core:deflate/decode_entry» st.codes (Int32.ofNat ts)
      (Int32.ofNat 1) (UInt64.ofNat (lsb data pos m))) (Int32.ofNat ent, Int32.ofNat 1) H) =>
    decode_pass_in st data input P a ts 1 pos m F H hHi hp he (by omega) hF ret ent 1 hfm (Nat.le_refl _) (by decide) hy
  simp only [«core:deflate/core:deflate/InflateState::decode»]
  -- The bits the loop ends with, and the entry it ends on.
  by_cases hin : pos + 1 ≤ data.size * 8
  rotate_left
  · have hb0 : b = 0 := by omega
    subst hb0
    obtain ⟨ent, hy, -⟩ := entry 0 ⟨hs31, ha, hw, hb⟩
    have := pass 0 default ⟨hs31, ha, hw, hb⟩ (Nat.le_refl _) ent hy
    simp only [show ¬ 1 ≤ 0 by decide, show ¬ pos + (0 + 1) ≤ data.size * 8 by omega, ↓reduceIte] at this
    refine ⟨_, Returns.bind (loop_leaves (H := H) _ _ (fun _ => (seekIn st data a pos 0, default)) 0 F 1 _ rfl (by omega)
      (fun _ h => absurd h (Nat.not_lt_zero _)) this) (Returns.pure _ _ _), fun s st' hok => ?_, fun _ => .inl rfl,
      _, _, rfl⟩
    obtain ⟨-, hL1, -, -, -, hin'⟩ := decode_sound _ data pos out s st' hok
    omega
  obtain ⟨k, m, hk, hm1, hfm, hmb⟩ : ∃ k m, k ≤ 1 ∧ 1 ≤ m ∧ FitsIn data a pos m ∧ m = b + 8 * k ∧
      (k = 1 → b = 0) := by
    by_cases hb0 : b = 0
    · exact ⟨1, 8, Nat.le_refl _, by decide, ⟨hs31, by omega, by omega, by omega⟩, by omega, fun _ => hb0⟩
    · exact ⟨0, b, by decide, by omega, ⟨hs31, ha, hw, hb⟩, by omega, fun h => absurd h (by decide)⟩
  obtain ⟨hmb, hkb⟩ := hmb
  obtain ⟨ent, hy, hent⟩ := entry m hfm
  have hdone := pass m default hfm (by omega) ent hy
  simp only [hm1, ↓reduceIte] at hdone
  refine ⟨_, Returns.bind (loop_leaves (H := H) _ _ (fun i => (seekIn st data a pos (b + 8 * i), default)) k F 1
    (seekIn st data a (pos + 1) (m - 1), .Ok (Int32.ofNat ent)) (by simp) (by omega) (fun i hi => ?_)
    (by rw [← hmb]; exact hdone)) (Returns.pure _ _ _), fun s st' hok => ?_, fun hno => ?_, _, _, rfl⟩
  · have hb0 := hkb (by omega)
    subst hb0
    obtain ⟨e0, hy0, -⟩ := entry 0 ⟨hs31, ha, hw, hb⟩
    have := pass 0 default ⟨hs31, ha, hw, hb⟩ (Nat.le_refl _) e0 hy0
    simp only [show ¬ 1 ≤ 0 by decide, show pos + (0 + 1) ≤ data.size * 8 by omega, ↓reduceIte] at this
    obtain rfl : i = 0 := by omega
    simp only [Nat.mul_zero, Nat.add_zero, Nat.zero_add, Nat.mul_one]
    exact this
  · rcases hent with ⟨s', -, hL', rfl, hdec⟩ | ⟨-, hno⟩
    · obtain ⟨rfl, -⟩ := EStateM.Result.ok.inj ((hdec hm1 (by omega)).symm.trans hok)
      simp only [hL', show b + 8 * ((1 - b + 7) / 8) - 1 = m - 1 by omega]
    · exact absurd hok (hno hm1 s st')
  · rcases hent with ⟨s', -, -, -, hdec⟩ | ⟨rfl, -⟩
    · exact absurd (hdec hm1 (by omega)) (hno _ _)
    · exact .inr rfl

theorem ddecode_returns {R0 : Nat} {la : Array UInt16} {lo n : Nat} {wa0 : Array UInt16} (h : DistOk R0 la lo n wa0)
    (st : TranslatedInflateBits.State) (data : ByteArray) (input : Input) (P Q ts pos b F w : Nat) (out : ByteArray)
    (H : Mem → Prop)
    (hH : ∀ mem, H mem → Holds P data 0 data.size mem ∧ Words Q (distWords R0 ts la lo n wa0) mem)
    (hp : input.block.ptr = Int32.ofNat P) (hq : st.codes.block.ptr = Int32.ofNat Q)
    (he : st.«end» = Int32.ofNat data.size) (hf : Fits data pos b) (hF : 8 < F) :
    ∃ r, Returns F («core:deflate/core:deflate/InflateState::decode» (seek st data pos b) input (Int32.ofNat ts)
        (Int32.ofNat (distRoot R0 (cntOf la lo n)))) r H ∧
      (∀ s st', (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨pos, out⟩ = .ok s st' →
        r = (.Ok (Int32.ofNat (decEnt 2 (distRoot R0 (cntOf la lo n)) (lensOf la lo n)[s]! s)),
          seek st data (pos + (lensOf la lo n)[s]!) (b + 8 * (((lensOf la lo n)[s]! - b + 7) / 8) - (lensOf la lo n)[s]!))) ∧
      ((∀ s st', (Huffman.ofLengths (lensOf la lo n)).decode ⟨data, w⟩ ⟨pos, out⟩ ≠ .ok s st') →
        r.1 = .Err .TruncatedDeflateData ∨ r.1 = .Ok (Int32.ofNat invalid)) ∧
      ∃ p c, r.2 = seek st data p c := by
  simpa only [seekIn_zero] using ddecode_in_returns h st data input P Q 0 ts pos b F w out H
    (by simpa only [ByteArray.extract_zero_size] using hH) hp hq (by rw [he, Nat.sub_zero]) (by omega) hf hF

end TranslatedInflateDecode
