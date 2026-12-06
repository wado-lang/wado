import TranslatedInflateTableHuffman

/-!
# `inflate_table` on lengths that form no complete code

`inflate_table_empty`: with no length at all, the table's two entries mark an
invalid code. `inflate_table_rejects`: lengths that ask for more codes than
there are, or leave some unused outside section 3.2.7's one exception, return
-1 and write nothing.
-/

open Wado Translated Zlib Zlib.Canonical TranslatedInflateBits TranslatedInflateTable TranslatedInflateTableRun
  TranslatedInflateTablePre TranslatedInflateTableSort TranslatedInflateTableMain TranslatedInflateTableHuffman

namespace TranslatedInflateTableEdge

/-- The entry that marks an invalid code: operation 64, one bit. -/
def invalid : Nat := pack 64 1 0

/-- With no length at all, `inflate_table` marks both entries of a one-bit
root table invalid. -/
theorem inflate_table_empty (ct : Nat) (la : Array UInt16) (nl lo n : Nat) (t : Table) (ts R0 : Nat)
    (wa0 : Array UInt16) (nw F P N : Nat) (Fr : Mem → Prop) (f : Nat → Option Nat)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) (hin : lo + n ≤ nl) (hn : n < 2 ^ 15)
    (hl16 : ∀ s, s < n → la[lo + s]!.toNat < 16) (hR0 : R0 ≤ 15) (hM0 : down (cntOf la lo n) 15 = 0)
    (htp : t.block.ptr = Int32.ofNat P) (htl : t.len = Int32.ofNat N) (hts : ts + 2 ≤ N)
    (hN : N < 2 ^ 31) (hF : 2 ^ 16 < F) (hFr : Framed P N Fr) :
    Runs F («core:zlib/inflate_table» (Int32.ofNat ct) { repr := la, used := Int32.ofNat nl } (Int32.ofNat lo)
        (Int32.ofNat n) t (Int32.ofNat ts) (Int32.ofNat R0) { repr := wa0, used := Int32.ofNat nw })
      (((0 : Int32), (1 : Int32), Int32.ofNat ts + 2), t, { repr := wa0, used := Int32.ofNat nw })
      (Tbl P N f Fr)
      (Tbl P N (fun j => if j = ts + 1 then some invalid else if j = ts then some invalid else f j) Fr) := by
  have hc : ∀ k, cntOf la lo n k < 2 ^ 16 := fun k => by have := cntOf_le la lo n k; omega
  have hM := down_le (cntOf la lo n) 15
  inflate_head
  refine runs_if_true (by rw [hM0]; rfl) ?_
  refine Runs.bind (Yields.runs (code_pack_yields 64 1 0 F (by decide) (by decide) (by decide) _)
    (fun _ _ => trivial)) ?_
  have hv : pack 64 1 0 < 2 ^ 31 := by decide
  refine Runs.bind (table_set_runs t P N ts (pack 64 1 0) F f Fr htp htl hN (by omega) hv hFr) ?_
  split
  rename_i heq
  cases heq
  refine Runs.bind (Yields.runs (code_pack_yields 64 1 0 F (by decide) (by decide) (by decide) _)
    (fun _ _ => trivial)) ?_
  simp only [i32_lit 1, i32_add]
  refine Runs.bind (table_set_runs t P N (ts + 1) (pack 64 1 0) F _ Fr htp htl hN (by omega) hv hFr) ?_
  exact Runs.pure _ _ _

set_option hygiene false in
/-- From the check for no lengths to the Kraft check, for some length. Needs
`hpos` and the context `inflate_head` needs. -/
local macro "inflate_to_check" : tactic => `(tactic| (
  have hlast := blk_last (cntOf la lo n) _ rfl hpos
  have hM1 := (blk_spec (cntOf la lo n) (offOf (cntOf la lo n) 16 - 1) (by omega)).1
  rw [hlast] at hM1
  have hup := blk_first (cntOf la lo n) _ rfl hpos
  have hb0 := (blk_spec (cntOf la lo n) 0 (by omega)).2.1
  inflate_head
  refine runs_if_false (i32_ne_zero _ hM1 (by omega)) ?_
  refine Runs.bind (Yields.runs (min_loop_yields (cntOf la lo n) _ 1 F _ _ hM1 (by omega) hc
    (fun j _ hj => min_pass_yields _ _ j F _ (by omega) (by omega))) (fun _ _ => trivial)) ?_
  rw [hup]
  refine Runs.bind (Yields.runs (i32_max_yields (min R0 (down (cntOf la lo n) 15)) (blk (cntOf la lo n) 0)
    F _ (by omega) (by omega)) (fun _ _ => trivial)) ?_))

/-- Lengths that ask, at some length, for more codes than there are return -1
and write nothing. -/
theorem inflate_table_oversubscribed (ct : Nat) (la : Array UInt16) (nl lo n : Nat) (t : Table) (ts R0 : Nat)
    (wa : L16) (F : Nat) (H : Mem → Prop)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) (hin : lo + n ≤ nl) (hn : n < 2 ^ 15)
    (hl16 : ∀ s, s < n → la[lo + s]!.toNat < 16) (hR0 : R0 ≤ 15) (hpos : 0 < offOf (cntOf la lo n) 16)
    (j0 : Nat) (hj1 : 1 ≤ j0) (hj15 : j0 ≤ 15) (hok : ∀ j, j < j0 → 0 ≤ lft (cntOf la lo n) j)
    (hbad : lft (cntOf la lo n) j0 < 0) (hF : 2 ^ 16 < F) :
    Runs F («core:zlib/inflate_table» (Int32.ofNat ct) { repr := la, used := Int32.ofNat nl } (Int32.ofNat lo)
        (Int32.ofNat n) t (Int32.ofNat ts) (Int32.ofNat R0) wa)
      (((-1 : Int32), (0 : Int32), (0 : Int32)), t, wa) H H := by
  have hc : ∀ k, cntOf la lo n k < 2 ^ 16 := fun k => by have := cntOf_le la lo n k; omega
  have hM := down_le (cntOf la lo n) 15
  inflate_to_check
  refine Runs.bind (Yields.runs (kraft_loop_bad (cntOf la lo n) F j0 default _ _ (by omega)
    ⟨fun a j hj ha => kraft_pass_yields _ a j F _ _ hj ha (hc _), fun _ => kraft_end_yields _ _ F _ _⟩
    hj1 hj15 hok hbad) (fun _ _ => trivial)) ?_
  split
  rename_i heq
  cases heq
  split
  rename_i heq
  cases heq
  refine runs_if_true rfl ?_
  exact Runs.pure _ _ _

theorem i32_bne (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) : (Int32.ofNat a != Int32.ofNat b) = decide (a ≠ b) := by
  by_cases h : a = b
  · subst h; simp
  · have : Int32.ofNat a ≠ Int32.ofNat b := fun e => by
      have := congrArg Int32.toInt e
      rw [Int32.toInt_ofNat_of_lt ha, Int32.toInt_ofNat_of_lt hb] at this
      omega
    simp [h, this]

/-- The exception to the completeness check: a distance code whose longest
length is 1. -/
theorem incomplete_yields (ct d F : Nat) (H : Mem → Prop) (hct : ct < 2 ^ 31) (hd : d < 2 ^ 31) :
    Yields F (do
      let x ← «core:zlib/DISTS_TYPE»
      pure (if (Int32.ofNat ct != x) = true then true else Int32.ofNat d != 1))
      (decide (¬ (ct = 2 ∧ d = 1))) H := by
  apply Yields.pure_of_eq
  simp only [i32_lit, i32_bne ct 2 hct (by decide), i32_bne d 1 hd (by decide)]
  by_cases h : ct = 2 <;> simp [h]

/-- Lengths that leave codes unused return -1 and write nothing, except for a
distance code of one length-1 code. -/
theorem inflate_table_incomplete (ct : Nat) (la : Array UInt16) (nl lo n : Nat) (t : Table) (ts R0 : Nat)
    (wa : L16) (F : Nat) (H : Mem → Prop)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) (hin : lo + n ≤ nl) (hn : n < 2 ^ 15)
    (hl16 : ∀ s, s < n → la[lo + s]!.toNat < 16) (hR0 : R0 ≤ 15) (hpos : 0 < offOf (cntOf la lo n) 16)
    (hok : ∀ D, D ≤ 15 → 0 ≤ lft (cntOf la lo n) D) (hleft : 0 < lft (cntOf la lo n) 15)
    (hone : ¬ (ct = 2 ∧ down (cntOf la lo n) 15 = 1)) (hct : ct < 2 ^ 31) (hF : 2 ^ 16 < F) :
    Runs F («core:zlib/inflate_table» (Int32.ofNat ct) { repr := la, used := Int32.ofNat nl } (Int32.ofNat lo)
        (Int32.ofNat n) t (Int32.ofNat ts) (Int32.ofNat R0) wa)
      (((-1 : Int32), (0 : Int32), (0 : Int32)), t, wa) H H := by
  have hc : ∀ k, cntOf la lo n k < 2 ^ 16 := fun k => by have := cntOf_le la lo n k; omega
  have hM := down_le (cntOf la lo n) 15
  inflate_to_check
  refine Runs.bind (Yields.runs (kraft_loop_ok (cntOf la lo n) F default _ _ (by omega)
    ⟨fun a j hj ha => kraft_pass_yields _ a j F _ _ hj ha (hc _), fun _ => kraft_end_yields _ _ F _ _⟩ hok)
    (fun _ _ => trivial)) ?_
  split
  rename_i heq
  cases heq
  split
  rename_i heq
  cases heq
  refine runs_if_false rfl ?_
  have hl := lft_le (cntOf la lo n) 15
  extract_lets
  refine runs_if_true ?_ ?_
  · have h15 : (2 : Int) ^ 15 = 32768 := by decide
    simp only [i32_lit, gt_iff_lt, i32_lt 0 (lft (cntOf la lo n) 15).toNat (by decide) (by omega)]
    simp only [decide_eq_true_iff]; omega
  refine Runs.bind (Yields.runs (incomplete_yields ct _ F _ hct (by omega)) (fun _ _ => trivial)) ?_
  refine runs_if_true (by simp only [decide_eq_true_eq]; omega) ?_
  exact Runs.pure _ _ _

/-! ## The one exception -/

theorem down_spec (c : Nat → Nat) : ∀ K, (1 ≤ down c K → c (down c K) ≠ 0) ∧ ∀ L, down c K < L → L ≤ K → c L = 0
  | 0 => ⟨fun h => by simp [down] at h, fun L h1 h2 => by simp [down] at h1; omega⟩
  | K + 1 => by
    obtain ⟨ih1, ih2⟩ := down_spec c K
    by_cases e : c (K + 1) ≠ 0
    · have hd : down c (K + 1) = K + 1 := by simp [down, e]
      rw [hd]
      exact ⟨fun _ => e, fun L h1 h2 => by omega⟩
    · have hd : down c (K + 1) = down c K := by simp [down, e]
      rw [hd]
      refine ⟨ih1, fun L h1 h2 => ?_⟩
      by_cases hL : L = K + 1
      · subst hL; omega
      · exact ih2 L h1 (by omega)

theorem lft_flat (c : Nat → Nat) (j : Nat) (hz : ∀ L, j < L → L ≤ 15 → c L = 0) :
    ∀ d, j + d ≤ 15 → lft c (j + d) = 2 ^ d * lft c j
  | 0, _ => by simp
  | d + 1, h => by
    rw [show j + (d + 1) = j + d + 1 by omega, lft, lft_flat c j hz d (by omega), hz (j + d + 1) (by omega) h,
      Int.pow_succ]
    simp only [Int.natCast_zero, Int.sub_zero]
    rw [Int.mul_comm (2 ^ d) 2, Int.mul_assoc]

theorem offOf_flat (c : Nat → Nat) (hz : ∀ L, 1 < L → L ≤ 15 → c L = 0) : ∀ d, d ≤ 14 → offOf c (2 + d) = c 1
  | 0, _ => by simp [offOf]
  | d + 1, h => by
    rw [show 2 + (d + 1) = 2 + d + 1 by omega, offOf_succ c _ (by omega), offOf_flat c hz d (by omega),
      hz (2 + d) (by omega) (by omega), Nat.add_zero]

/-- Section 3.2.7's one exception, as the counts say it: a code whose longest
length is 1 that leaves codes unused has one code. -/
theorem one_code_iff (c : Nat → Nat) (hleft : 0 < lft c 15) :
    down c 15 = 1 ↔ offOf c 16 = 1 ∧ c 1 = 1 := by
  constructor
  · intro hd
    obtain ⟨h1, h2⟩ := down_spec c 15
    rw [hd] at h1 h2
    have hz : ∀ L, 1 < L → L ≤ 15 → c L = 0 := h2
    have hl := lft_flat c 1 (fun L a b => hz L a b) 14 (by omega)
    have h14 : (2 : Int) ^ 14 = 16384 := by decide
    have h1' : lft c 1 = 2 - (c 1 : Int) := by simp [lft]
    rw [show 1 + 14 = 15 by omega, h14, h1'] at hl
    have hc1 := h1 (Nat.le_refl _)
    have : c 1 = 1 := by omega
    exact ⟨by rw [offOf_flat c hz 14 (by omega)]; exact this, this⟩
  · rintro ⟨ho, hc1⟩
    have hz : ∀ L, 1 < L → L ≤ 15 → c L = 0 := by
      intro L a b
      have e1 := offOf_le c 2 L (by omega)
      have e2 := offOf_le c (L + 1) 16 (by omega)
      rw [offOf_succ c L (by omega)] at e2
      rw [offOf_succ c 1 (by omega), offOf_one] at e1
      omega
    exact down_eq c 1 (Nat.le_refl _) (by omega) 15 (by omega) (fun L a b => hz L a b)

/-! ## The spec's check reads the same counts -/

theorem count_eq (la : Array UInt16) (lo n L : Nat) (hL1 : 1 ≤ L) (hL : L ≤ 15) :
    (Huffman.ofLengths (lensOf la lo n)).count[L]! = cntOf la lo n L := by
  rw [count_ofLengths _ _ hL, blCount_eq la lo n L hL1]

theorem left_foldl (h : Huffman) (c : Nat → Nat) (hc : ∀ L, 1 ≤ L → L ≤ 15 → h.count[L]! = c L) :
    ∀ k, k ≤ 15 → (List.range k).foldl (init := (1 : Int)) (fun (left : Int) l => left * 2 - (h.count[l + 1]! : Int)) =
      lft c k
  | 0, _ => rfl
  | k + 1, hk => by
    rw [List.range_succ, List.foldl_append, left_foldl h c hc k (by omega), List.foldl_cons, List.foldl_nil,
      hc (k + 1) (by omega) hk, lft]
    omega

theorem left_eq (la : Array UInt16) (lo n : Nat) :
    (Huffman.ofLengths (lensOf la lo n)).left = lft (cntOf la lo n) 15 :=
  left_foldl _ _ (fun L h1 h2 => count_eq la lo n L h1 h2) 15 (Nat.le_refl _)

theorem used_eq (la : Array UInt16) (lo n : Nat) :
    (Huffman.ofLengths (lensOf la lo n)).used = offOf (cntOf la lo n) 16 := by
  have : ∀ m, m ≤ 15 → ((List.range m).flatMap (fun l => withLength (lensOf la lo n) (l + 1))).length =
      offOf (cntOf la lo n) (m + 1) := by
    intro m hm
    rw [← indexOf_eq, offOf_indexOf (cntOf la lo n) (blCount (lensOf la lo n)) rfl
      (fun k hk => blCount_eq la lo n k hk)]
  simp only [Huffman.used, Huffman.ofLengths, List.size_toArray]
  exact this 15 (Nat.le_refl _)

/-- Once negative, what is left stays negative. -/
theorem lft_neg (c : Nat → Nat) (j : Nat) (h : lft c j < 0) : ∀ d, lft c (j + d) < 0
  | 0 => h
  | d + 1 => by
    have := lft_neg c j h d
    rw [show j + (d + 1) = j + d + 1 by omega, lft]; omega

/-- The first length where too many codes are asked for. -/
theorem lft_first (c : Nat → Nat) : ∀ k, lft c k < 0 → ∃ j0, 1 ≤ j0 ∧ j0 ≤ k ∧ (∀ j, j < j0 → 0 ≤ lft c j) ∧ lft c j0 < 0
  | 0, h => by simp [lft] at h
  | k + 1, h => by
    by_cases hk : lft c k < 0
    · obtain ⟨j0, a, b, d, e⟩ := lft_first c k hk
      exact ⟨j0, a, by omega, d, e⟩
    · refine ⟨k + 1, by omega, Nat.le_refl _, fun j hj => ?_, h⟩
      by_cases hj' : lft c j < 0
      · have := lft_neg c j hj' (k - j); rw [show j + (k - j) = k by omega] at this; omega
      · omega

/-- The spec's check accepts exactly the counts `inflate_table` builds a table
for: none asks for more codes than there are, and none is left unused but in a
distance code of one length-1 code. -/
theorem check_ok_iff (la : Array UInt16) (lo n : Nat) (isDistance : Bool) (env : Env) (st : Zlib.State) :
    (Huffman.ofLengths (lensOf la lo n)).check isDistance env st = .ok ((), st) ↔
      (∀ D, D ≤ 15 → 0 ≤ lft (cntOf la lo n) D) ∧
        (lft (cntOf la lo n) 15 = 0 ∨
          (isDistance = true ∧ offOf (cntOf la lo n) 16 = 1 ∧ cntOf la lo n 1 = 1)) := by
  have hneg : (∀ D, D ≤ 15 → 0 ≤ lft (cntOf la lo n) D) ↔ 0 ≤ lft (cntOf la lo n) 15 := by
    refine ⟨fun h => h 15 (Nat.le_refl _), fun h D hD => ?_⟩
    by_cases hD' : lft (cntOf la lo n) D < 0
    · have := lft_neg _ D hD' (15 - D); rw [show D + (15 - D) = 15 by omega] at this; omega
    · omega
  rw [hneg]
  simp only [Huffman.check, left_eq, used_eq, count_eq la lo n 1 (Nat.le_refl _) (by decide)]
  by_cases h0 : lft (cntOf la lo n) 15 < 0
  · simp [h0, throw, throwThe, MonadExceptOf.throw, liftM, monadLift, MonadLift.monadLift, StateT.lift, bind,
      ReaderT.bind, StateT.bind, Except.bind]
    omega
  · simp [h0, throw, throwThe, MonadExceptOf.throw, liftM, monadLift, MonadLift.monadLift, pure]
    split
    · rename_i hc
      simp only [ReaderT.pure, StateT.pure, pure, Except.pure, true_iff]
      refine ⟨by omega, ?_⟩
      rcases hc with hc | ⟨⟨a, b⟩, d⟩
      · exact Or.inl hc
      · exact Or.inr ⟨a, b, d⟩
    · rename_i hc
      simp only [StateT.lift, bind, Except.bind, reduceCtorEq, false_iff, not_and]
      intro _ h
      rcases h with h | ⟨a, b, d⟩
      · exact hc (Or.inl h)
      · exact hc (Or.inr ⟨⟨a, b⟩, d⟩)

end TranslatedInflateTableEdge
