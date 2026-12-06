import TranslatedInflateTableMain

/-!
# The table `inflate_table` builds decodes `Huffman.ofLengths`

The counting sort lists the symbols in the order section 3.2.2 of RFC 1951
hands out codes in, so the `i`-th sorted symbol's code is the model's `i`-th
code, `seqCode`.
-/

open Wado Translated Zlib Zlib.Canonical TranslatedInflateBits TranslatedInflateTable TranslatedInflateTableRun
  TranslatedInflateTablePre TranslatedInflateTableSort TranslatedInflateTableMain

namespace TranslatedInflateTableHuffman

/-- The `n` lengths from `lo`, as the spec decoder takes them. -/
def lensOf (la : Array UInt16) (lo n : Nat) : Array Nat :=
  ((List.range n).map fun s => la[lo + s]!.toNat).toArray

theorem lensOf_size (la : Array UInt16) (lo n : Nat) : (lensOf la lo n).size = n := by
  simp [lensOf]

theorem lensOf_get (la : Array UInt16) (lo n s : Nat) (hs : s < n) : (lensOf la lo n)[s]! = la[lo + s]!.toNat := by
  simp [lensOf, List.getElem?_range hs]

theorem rank_eq (la : Array UInt16) (lo n L : Nat) :
    ∀ j, j ≤ n → ((List.range j).filter ((lensOf la lo n)[·]! == L)).length = cntOf la lo j L
  | 0, _ => by simp [cntOf]
  | j + 1, hj => by
    rw [cntOf_succ, ← rank_eq la lo n L j (by omega)]
    simp only [List.range_succ, List.filter_append, List.length_append, List.filter_cons, List.filter_nil,
      lensOf_get la lo n j (by omega), beq_iff_eq]
    split <;> simp

theorem blCount_eq (la : Array UInt16) (lo n L : Nat) (hL : 1 ≤ L) :
    blCount (lensOf la lo n) L = cntOf la lo n L := by
  simp only [blCount, show L ≠ 0 by omega, ↓reduceIte, withLength, lensOf_size]
  exact rank_eq la lo n L n (Nat.le_refl _)

/-! ## The sorted codes are the canonical ones -/

theorem offOf_indexOf (c c0 : Nat → Nat) (h0 : c0 0 = 0) (hc : ∀ k, 1 ≤ k → c0 k = c k) :
    ∀ L, offOf c L = indexOf c0 L
  | 0 => rfl
  | L + 1 => by
    simp only [offOf, indexOf, offOf_indexOf c c0 h0 hc L]
    by_cases e : L = 0
    · subst e; simp [h0]
    · simp [e, hc L (by omega)]

theorem firstCode_zero (c : Nat → Nat) : ∀ L, (∀ k, k < L → c k = 0) → firstCode c L = 0
  | 0, _ => rfl
  | L + 1, h => by simp [firstCode, firstCode_zero c L (fun k hk => h k (by omega)), h L (by omega)]

theorem firstCode_gap (c : Nat → Nat) (L : Nat) :
    ∀ d, (∀ k, L < k → k < L + d + 1 → c k = 0) → firstCode c (L + d + 1) = (firstCode c L + c L) * 2 ^ (d + 1)
  | 0, _ => by simp [firstCode]
  | d + 1, h => by
    rw [show L + (d + 1) + 1 = L + d + 1 + 1 by omega, firstCode,
      firstCode_gap c L d (fun k h1 h2 => h k h1 (by omega)), h (L + d + 1) (by omega) (by omega), Nat.add_zero,
      Nat.pow_succ 2 (d + 1), Nat.mul_assoc]

/-- The `i`-th code in canonical order is the first code of its length plus
its place in its block. -/
theorem seqCode_blk (c c0 : Nat → Nat) (h0 : c0 0 = 0) (hc : ∀ k, 1 ≤ k → c0 k = c k) :
    ∀ i, i < offOf c 16 → seqCode (blk c) i = firstCode c0 (blk c i) + (i - offOf c (blk c i))
  | 0, hi => by
    obtain ⟨b1, -, b2, -⟩ := blk_spec c 0 hi
    have hz : ∀ k, k < blk c 0 → c0 k = 0 := by
      intro k hk
      by_cases e : k = 0
      · subst e; exact h0
      · have := offOf_le c (k + 1) (blk c 0) (by omega)
        rw [offOf_succ c k (by omega)] at this
        rw [hc k (by omega)]; omega
    simp [seqCode, firstCode_zero c0 _ hz]
  | i + 1, hi => by
    have ih := seqCode_blk c c0 h0 hc i (by omega)
    obtain ⟨a1, -, a2, a3⟩ := blk_spec c i (by omega)
    obtain ⟨b1, -, b2, b3⟩ := blk_spec c (i + 1) hi
    have hmono := blk_mono c _ rfl i hi
    rw [seqCode, ih]
    by_cases e : blk c (i + 1) = blk c i
    · rw [e, Nat.sub_self, Nat.pow_zero, Nat.mul_one]; rw [e] at b2; omega
    · have hle := offOf_le c (blk c i + 1) (blk c (i + 1)) (by omega)
      have hs := offOf_succ c (blk c i) a1
      obtain ⟨d, hd⟩ : ∃ d, blk c (i + 1) = blk c i + d + 1 := ⟨blk c (i + 1) - blk c i - 1, by omega⟩
      have hz : ∀ k, blk c i < k → k < blk c i + d + 1 → c0 k = 0 := by
        intro k h1 h2
        have e1 := offOf_le c (blk c i + 1) k (by omega)
        have e2 := offOf_le c (k + 1) (blk c (i + 1)) (by omega)
        rw [offOf_succ c k (by omega)] at e2
        rw [hc k (by omega)]; omega
      rw [hd, firstCode_gap c0 _ d hz, hc _ a1, show blk c i + d + 1 - blk c i = d + 1 by omega]
      rw [hd] at b2 hle
      have e1 : i - offOf c (blk c i) + 1 = c (blk c i) := by omega
      have e2 : i + 1 - offOf c (blk c i + d + 1) = 0 := by omega
      rw [Nat.add_assoc, e1, e2]; rfl

/-- The sorted symbol at `i` has the canonical code the model gives the `i`-th code. -/
theorem code_sorted (la wa0 : Array UInt16) (lo n i : Nat) (hn : n < 2 ^ 16)
    (hi : i < offOf (cntOf la lo n) 16) (hw : n ≤ wa0.size) :
    code (lensOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)[i]!.toNat = seqCode (blk (cntOf la lo n)) i := by
  have hmn := offOf_cnt_le la lo n 16
  obtain ⟨hs, hL, hr⟩ := sorted_rank la wa0 lo n i hn hi (by omega)
  obtain ⟨b1, -, -, -⟩ := blk_spec _ i hi
  rw [seqCode_blk _ (blCount (lensOf la lo n)) rfl (fun k hk => blCount_eq la lo n k hk) i hi, code,
    lensOf_get la lo n _ hs, hL, rank_eq la lo n _ _ (by omega), hr]
  rfl

theorem readMsb_lt (input : ByteArray) (pos : Nat) : ∀ n, readMsb input pos n < 2 ^ n
  | 0 => by simp [readMsb]
  | n + 1 => by
    have := readMsb_lt input pos n
    have := bitAt_lt input (pos + n)
    rw [readMsb, Nat.pow_succ]; omega

/-- The operation and value of symbol `s`'s entry, by `codetype`: a literal or
code length is its own value, 256 ends the block, and a length or distance
code takes its extra bits (plus 16) and base from section 3.2.5's tables. -/
def symEnt (ct s : Nat) : Nat × Nat :=
  if ct = 0 then (0, s)
  else if ct = 1 then
    if s < 256 then (0, s) else if s = 256 then (96, 0) else (lextArr[s - 257]!.toNat, lbaseArr[s - 257]!.toNat)
  else (dextArr[s]!.toNat, dbaseArr[s]!.toNat)

theorem ent_sym (ct : Nat) (wa : Array UInt16) (i : Nat) (h19 : ct = 0 → wa[i]!.toNat < 19) :
    entOf wa (selOf ct wa).2.1 (selOf ct wa).2.2 (selOf ct wa).1 i = symEnt ct wa[i]!.toNat := by
  simp only [entOf, selOf, symEnt]
  by_cases h0 : ct = 0
  · have := h19 h0; simp only [h0, ↓reduceIte, show wa[i]!.toNat + 1 < 20 by omega]
  · by_cases h1 : ct = 1
    · simp only [h1, ↓reduceIte, show (1 : Nat) ≠ 0 by decide]
      split
      · simp only [show wa[i]!.toNat < 256 by omega, ↓reduceIte]
      · split
        · simp only [show ¬ wa[i]!.toNat < 256 by omega, show wa[i]!.toNat ≠ 256 by omega, ↓reduceIte]
        · rw [show wa[i]!.toNat = 256 by omega]; rfl
    · simp only [h0, h1, ↓reduceIte, show ¬ wa[i]!.toNat + 1 < 0 by omega, Nat.zero_le, Nat.sub_zero]

/-- The table the main loop leaves. -/
def tabOf (ct R0 ts : Nat) (la : Array UInt16) (lo n : Nat) (wa0 : Array UInt16) : Nat → Option Nat :=
  (run (paramsOf ct R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n)
    (offOf (cntOf la lo n) 16)).tab

/-- For a complete code, any bits `b` start with the code of a symbol `s`, the
one `Huffman.decode` reads from such bits. The root entry at `b`'s first
`root` bits holds `s`'s entry if its code fits the root, and otherwise points
to a sub-table, `E` bits wide at `V` past the root's start, whose entry at the
bits that follow holds `s`'s. -/
theorem table_decodes (ct : Nat) (la : Array UInt16) (lo n R0 ts : Nat) (wa0 : Array UInt16)
    (hn : n < 2 ^ 16) (hl16 : ∀ s, s < n → la[lo + s]!.toNat < 16)
    (hsym : n ≤ if ct = 0 then 19 else if ct = 1 then 288 else 32) (hw : n ≤ wa0.size)
    (hpos : 0 < offOf (cntOf la lo n) 16) (hok : ∀ D, D ≤ 15 → 0 ≤ lft (cntOf la lo n) D)
    (hzero : lft (cntOf la lo n) 15 = 0) (b : Nat) :
    ∃ s, s < n ∧ 1 ≤ (lensOf la lo n)[s]! ∧
      b % 2 ^ (lensOf la lo n)[s]! = rev (lensOf la lo n)[s]! (code (lensOf la lo n) s) ∧
      ((lensOf la lo n)[s]! ≤ rootOf R0 (cntOf la lo n) →
        tabOf ct R0 ts la lo n wa0 (ts + b % 2 ^ rootOf R0 (cntOf la lo n)) =
          some (pack (symEnt ct s).1 (lensOf la lo n)[s]! (symEnt ct s).2)) ∧
      (rootOf R0 (cntOf la lo n) < (lensOf la lo n)[s]! → ∃ E V, 1 ≤ E ∧ E ≤ 15 ∧
        V ≤ 2 ^ rootOf R0 (cntOf la lo n) +
          subSum (blk (cntOf la lo n)) (offOf (cntOf la lo n) 16) (rootOf R0 (cntOf la lo n)) (offOf (cntOf la lo n) 16) ∧
        tabOf ct R0 ts la lo n wa0 (ts + b % 2 ^ rootOf R0 (cntOf la lo n)) =
          some (pack E (rootOf R0 (cntOf la lo n)) V) ∧
        tabOf ct R0 ts la lo n wa0 (ts + V + b / 2 ^ rootOf R0 (cntOf la lo n) % 2 ^ E) =
          some (pack (symEnt ct s).1 ((lensOf la lo n)[s]! - rootOf R0 (cntOf la lo n)) (symEnt ct s).2)) ∧
      ∀ (input out : ByteArray) (pos w : Nat), lsb input pos (lensOf la lo n)[s]! = b % 2 ^ (lensOf la lo n)[s]! →
        (pos + (lensOf la lo n)[s]! - 1) / 8 < input.size →
        (Huffman.ofLengths (lensOf la lo n)).decode ⟨input, w⟩ ⟨pos, out⟩ = .ok (s, ⟨pos + (lensOf la lo n)[s]!, out⟩) := by
  have hc16 : ∀ k, 16 ≤ k → cntOf la lo n k = 0 := by
    intro k hk
    by_cases h : 0 < cntOf la lo n k
    · obtain ⟨s, hs, hL, -⟩ := cntOf_hit la lo k 0 n h
      have := hl16 s hs; omega
    · omega
  have hmn := offOf_cnt_le la lo n 16
  have hM := down_le (cntOf la lo n) 15
  have hb0 := (blk_spec (cntOf la lo n) 0 (by omega)).2.1
  obtain ⟨hC, hfull⟩ := blk_codes (cntOf la lo n) _ rfl hpos hc16 hok hzero
    (entOf (workArr la lo (cntOf la lo n) wa0 n) (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).2.1
      (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).2.2 (selOf ct (workArr la lo (cntOf la lo n) wa0 n)).1)
    (rootOf R0 (cntOf la lo n)) ts
  obtain ⟨i, hi, hbi, hroot, hsub⟩ := run_decode hC hfull (by simp only [rootOf]; omega)
    (by simp only [rootOf]; omega) (cntOf la lo n) (blk_rem _ _ rfl hc16) b
  obtain ⟨hs, hL, -⟩ := sorted_rank la wa0 lo n i (by omega) hi (by omega)
  have hcode := code_sorted la wa0 lo n i (by omega) hi hw
  have hent := ent_sym ct (workArr la lo (cntOf la lo n) wa0 n) i (fun h0 => by
    simp only [h0, ↓reduceIte] at hsym; omega)
  have hLs : (lensOf la lo n)[(workArr la lo (cntOf la lo n) wa0 n)[i]!.toNat]! = blk (cntOf la lo n) i := by
    rw [lensOf_get la lo n _ hs, hL]
  obtain ⟨b1, b15, -, -⟩ := blk_spec _ i hi
  refine ⟨_, hs, by rw [hLs]; exact b1, by rw [hLs, hcode]; exact hbi, fun hR => ?_, fun hR => ?_, ?_⟩
  · rw [hLs] at hR
    have := hroot hR
    simp only [tabOf, entry, paramsOf, hent] at this ⊢
    rw [hLs]; exact this
  · rw [hLs] at hR ⊢
    obtain ⟨h1, h2⟩ := hsub hR
    obtain ⟨-, hend, hRe, -⟩ := runEnd_spec hC.mono (rootOf R0 (cntOf la lo n)) (offOf (cntOf la lo n) 16 - i - 1) i
      (by omega) hR
    have hEM := hC.le_M _ hend
    obtain ⟨-, -, hre, -⟩ := hC.runStart_spec i hi hR
    simp only at hRe hEM hre
    simp only [ptrEntry, hre] at h1
    have hrs := runStart_le (blk (cntOf la lo n)) (rootOf R0 (cntOf la lo n)) i
    have hmono := subSum_mono (blk (cntOf la lo n)) (offOf (cntOf la lo n) 16) (rootOf R0 (cntOf la lo n))
      (offOf (cntOf la lo n) 16 - runStart (blk (cntOf la lo n)) (rootOf R0 (cntOf la lo n)) i)
      (runStart (blk (cntOf la lo n)) (rootOf R0 (cntOf la lo n)) i)
    rw [show runStart (blk (cntOf la lo n)) (rootOf R0 (cntOf la lo n)) i + (offOf (cntOf la lo n) 16 -
      runStart (blk (cntOf la lo n)) (rootOf R0 (cntOf la lo n)) i) = offOf (cntOf la lo n) 16 by omega] at hmono
    refine ⟨_, _, by omega, by omega, by omega, h1, ?_⟩
    simp only [tabOf, entry, paramsOf, hent, base] at h2 ⊢
    simpa only [Nat.add_assoc] using h2
  · intro input out pos w hlsb hbits
    rw [hLs] at hlsb hbits ⊢
    have hfit := hC.fits i hi
    simp only at hfit
    have hr : readMsb input pos (blk (cntOf la lo n) i) = code (lensOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)[i]!.toNat := by
      rw [hcode]
      refine rev_inj _ _ _ (readMsb_lt _ _ _) hfit ?_
      rw [← lsb_readMsb, hlsb, hbi]
    have := decode_canonical (w := w) (lensOf la lo n) _ (by rw [lensOf_size]; exact hs) (by rw [hLs]; exact b1)
      (by rw [hLs]; exact b15) input pos out (by rw [hLs]; exact hbits) (by rw [hLs]; exact hr)
    rw [hLs] at this
    exact this

/-- info: 'TranslatedInflateTableHuffman.table_decodes' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms table_decodes

end TranslatedInflateTableHuffman
