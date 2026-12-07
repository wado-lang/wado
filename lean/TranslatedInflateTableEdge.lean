import TranslatedInflateTableHuffman

/-!
# `inflate_table` on lengths that form no complete code

`inflate_table_empty`: with no length at all, the table's two entries mark an
invalid code. `inflate_table_oversubscribed` and `inflate_table_incomplete`:
lengths that ask for more codes than there are, or leave some unused outside
section 3.2.7's one exception, return -1 and write nothing.
`inflate_table_one`: that exception, a distance code of one length-1 code.

`check_ok_iff`, `empty_decodes` and `one_decodes` say the spec's check and
decode agree at each of these edges.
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
    (hN : N < 2 ^ 31) (hF : 2 ^ 16 < F) (hFr : Framed P ts N Fr) :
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
  refine Runs.bind (table_set_runs t P ts N ts (pack 64 1 0) F f Fr htp htl hN (by omega) (by omega) hv hFr) ?_
  split
  rename_i heq
  cases heq
  refine Runs.bind (Yields.runs (code_pack_yields 64 1 0 F (by decide) (by decide) (by decide) _)
    (fun _ _ => trivial)) ?_
  simp only [i32_lit 1, i32_add]
  refine Runs.bind (table_set_runs t P ts N (ts + 1) (pack 64 1 0) F _ Fr htp htl hN (by omega) (by omega) hv hFr) ?_
  exact Runs.pure _ _ _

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
  inflate_facts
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

set_option hygiene false in
/-- From the start to the test for the distance code of one length-1 code, for
lengths the Kraft check accepts that leave codes unused. Needs `hok`, `hleft`
and what `inflate_to_check` needs. -/
local macro "inflate_to_incomplete" : tactic => `(tactic| (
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
  refine Runs.bind (Yields.runs (incomplete_yields _ _ F _ (by omega) (by omega)) (fun _ _ => trivial)) ?_))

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
  inflate_facts
  inflate_to_incomplete
  refine runs_if_true (by simp only [decide_eq_true_eq]; omega) ?_
  exact Runs.pure _ _ _

/-! ## The one exception -/

/-- For one code of one bit, under a root of one bit, the main loop makes one
pass, which writes the code's entry at index 0. -/
theorem one_loop_runs (p : Params) (cnt : Nat → Nat) (hl0 : p.l 0 = 1) (hM : p.M = 1) (hR : p.R = 1)
    (hc1 : cnt 1 = 1) (hcnt16 : ∀ k, cnt k < 2 ^ 16)
    (t : Table) (ts : Nat) (wa : Array UInt16) (nw mv : Nat) (ea ba la : Array UInt16)
    (nl off E F P N : Nat) (Fr : Mem → Prop)
    (hwa : wa.size = nw) (hnw : nw < 2 ^ 31) (h1 : 1 ≤ nw) (hmv : mv < 2 ^ 15)
    (hent : p.ent 0 = entOf wa ea ba mv 0) (hw : wa[0]!.toNat < 2 ^ 15)
    (heb : mv ≤ wa[0]!.toNat → wa[0]!.toNat - mv < ea.size ∧ wa[0]!.toNat - mv < ba.size)
    (hea' : ea.size < 2 ^ 31) (hba' : ba.size < 2 ^ 31)
    (hop : (p.ent 0).1 < 256) (hval : (p.ent 0).2 < 2 ^ 15)
    (hts : p.ts = ts) (htp : t.block.ptr = Int32.ofNat P) (htl : t.len = Int32.ofNat N)
    (hE : 2 ≤ E) (hE15 : E < 2 ^ 15) (hEN : ts + 2 ≤ N)
    (hN : N < 2 ^ 31) (hF : 2 ^ 16 < F) (hFr : Framed P ts N Fr)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) :
    Runs F (Wado.loop (enc t (start p cnt)) (passBody (Int32.ofNat ts) { repr := wa, used := Int32.ofNat nw }
        (Int32.ofNat mv) { repr := ea, used := Int32.ofNat ea.size } { repr := ba, used := Int32.ofNat ba.size }
        { repr := la, used := Int32.ofNat nl } (Int32.ofNat off) (Int32.ofNat p.M) (Int32.ofNat p.R)
        (UInt32.ofNat (2 ^ p.R - 1)) (Int32.ofNat E)))
      (0, enc t (run p cnt 1)) (Tbl P N (fun _ => none) Fr) (Tbl P N (run p cnt 1).tab Fr) := by
  have hdone' : (start p cnt).done' p = true := by simp [St.done', St.cnt', start, hl0, hM, hc1]
  have hno : ¬ (start p cnt).Opening p := fun ho => by rw [ho.1] at hdone'; exact absurd hdone' (by decide)
  refine loop_runs _ _ (fun i => enc t (run p cnt i)) (fun i => Tbl P N (run p cnt i).tab Fr) _ 1 F 0 _
    rfl (by omega) ?_ ?_
  · intro i hi
    obtain rfl : i = 0 := by omega
    have hcnt' : ∀ k, (start p cnt).cnt' k < 2 ^ 16 := by
      intro k; have := hcnt16 k; unfold St.cnt'; split <;> simp only [start] <;> omega
    refine pass_runs p (start p cnt) t ts wa nw mv ea ba la nl off E F P N Fr rfl hwa hnw (by simp [start]; omega)
      hmv hent hw heb hea' hba' (by simp [start, hl0]) (by simp [start, hl0]) (by omega) (by omega)
      (by simp [start]) ?_ (Or.inl rfl) hts htp htl ?_ (by omega) (by rw [hR]; omega) (fun ho => absurd ho hno)
      (by simp [start]) (by simp [start, hl0, hR]) (by simp [start, hR]) (by simp [start, hl0]) ?_ hN hop hval hF (by simp [start, hts]) hFr
      hcnt16 (by simp [start, hl0, hc1]) hcnt' hla hnl (fun _ hne => absurd (show (start p cnt).len = p.M by simp [start, hl0, hM]) hne)
    · simp [St.len', St.cnt', start, hl0, hM, hc1]
    · show (if (start p cnt).Opening p then _ else (start p cnt).used) ≤ E
      simp only [hno, ↓reduceIte]; simp only [start, hR]; omega
    · simp only [start, hR, hts]; omega
  · have hdn : (run p cnt 1).done = true := hdone'
    unfold passBody enc
    simp only [hdn, Bool.not_true, Bool.not_false, ↓reduceIte]
    exact Runs.pure _ _ _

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

/-- No length at all, as the longest length and as the number of codes say it. -/
theorem down_zero_iff (c : Nat → Nat) : down c 15 = 0 ↔ offOf c 16 = 0 := by
  have hoff : ∀ k, k ≤ 15 → (∀ L, 1 ≤ L → L ≤ k → c L = 0) → offOf c (k + 1) = 0 := by
    intro k
    induction k with
    | zero => intro _ _; exact offOf_one c
    | succ k ih =>
      intro hk h
      rw [offOf_succ c (k + 1) (by omega), ih (by omega) (fun L a b => h L a (by omega)), h (k + 1) (by omega)
        (Nat.le_refl _)]
  have hdown : ∀ k, (∀ L, 1 ≤ L → L ≤ k → c L = 0) → down c k = 0 := by
    intro k
    induction k with
    | zero => intro _; rfl
    | succ k ih =>
      intro h
      simp only [down, h (k + 1) (by omega) (Nat.le_refl _), ne_eq, not_true_eq_false, ↓reduceIte]
      exact ih (fun L a b => h L a (by omega))
  constructor
  · intro hd
    exact hoff 15 (Nat.le_refl _) fun L a b => (down_spec c 15).2 L (by omega) b
  · intro ho
    refine hdown 15 fun L a b => ?_
    have e1 := offOf_le c (L + 1) 16 (by omega)
    rw [offOf_succ c L a] at e1
    omega

theorem one_facts (c : Nat → Nat) (hone : offOf c 16 = 1) (hc1 : c 1 = 1) :
    (∀ L, 1 < L → L ≤ 15 → c L = 0) ∧ down c 15 = 1 ∧ blk c 0 = 1 ∧ ∀ R0, rootOf R0 c = 1 := by
  have hz : ∀ L, 1 < L → L ≤ 15 → c L = 0 := by
    intro L a b
    have e1 := offOf_le c 2 L (by omega)
    have e2 := offOf_le c (L + 1) 16 (by omega)
    rw [offOf_succ _ L (by omega)] at e2
    rw [offOf_succ _ 1 (by omega), offOf_one] at e1
    omega
  have hd1 : down c 15 = 1 := down_eq _ 1 (Nat.le_refl _) (by omega) 15 (by omega) (fun L a b => hz L a b)
  have hb1 : blk c 0 = 1 :=
    blk_eq _ 0 1 (by omega) ⟨by rw [offOf_one]; omega, by rw [offOf_succ _ 1 (Nat.le_refl _), offOf_one]; omega⟩
  exact ⟨hz, hd1, hb1, fun R0 => by simp only [rootOf, hd1, hb1]; omega⟩

/-- One length-1 code asks for no more codes than there are, and leaves some
unused. -/
theorem one_left (c : Nat → Nat) (hone : offOf c 16 = 1) (hc1 : c 1 = 1) :
    (∀ D, D ≤ 15 → 0 ≤ lft c D) ∧ 0 < lft c 15 := by
  have hz := (one_facts c hone hc1).1
  have hl1 : lft c 1 = 1 := by simp [lft, hc1]
  have hlft := lft_flat c 1 hz
  refine ⟨fun D hD => ?_, ?_⟩
  · by_cases h0 : D = 0
    · subst h0; simp [lft]
    · have := hlft (D - 1) (by omega); rw [show 1 + (D - 1) = D by omega, hl1] at this
      rw [this]; exact Int.mul_nonneg (Int.pow_nonneg (by decide)) (by decide)
  · have := hlft 14 (by omega); rw [show 1 + 14 = 15 by omega, hl1] at this; rw [this]; decide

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
    exact (one_facts c ho hc1).2.1

/-- A distance code of one length-1 code: `inflate_table` writes the code's
entry at index 0 of a one-bit root table and marks index 1 invalid. -/
theorem inflate_table_one (la : Array UInt16) (nl lo n : Nat) (t : Table) (ts R0 : Nat)
    (wa0 : Array UInt16) (nw F P N : Nat) (Fr : Mem → Prop)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) (hin : lo + n ≤ nl) (hn : n < 2 ^ 15)
    (hl16 : ∀ s, s < n → la[lo + s]!.toNat < 16) (hsym : n ≤ 32)
    (hwa : wa0.size = nw) (hnw : nw < 2 ^ 31) (hnn : n ≤ nw) (hR0 : R0 ≤ 15)
    (hone : offOf (cntOf la lo n) 16 = 1) (hc1 : cntOf la lo n 1 = 1)
    (htp : t.block.ptr = Int32.ofNat P) (htl : t.len = Int32.ofNat N) (hEN : ts + enoughOf 2 ≤ N)
    (hN : N < 2 ^ 31) (hF : 2 ^ 16 < F) (hFr : Framed P ts N Fr) :
    Runs F («core:zlib/inflate_table» (Int32.ofNat 2) { repr := la, used := Int32.ofNat nl } (Int32.ofNat lo)
        (Int32.ofNat n) t (Int32.ofNat ts) (Int32.ofNat R0) { repr := wa0, used := Int32.ofNat nw })
      (((0 : Int32), Int32.ofNat 1, Int32.ofNat ts + Int32.ofNat 2),
        t, { repr := workArr la lo (cntOf la lo n) wa0 n, used := Int32.ofNat nw })
      (Tbl P N (fun _ => none) Fr)
      (Tbl P N (fun j => if j = ts + 1 then some invalid else
        (run (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n) 1).tab j) Fr) := by
  obtain ⟨hz, hd1, hb1, hroot⟩ := one_facts _ hone hc1
  have hroot := hroot R0
  have hpos : 0 < offOf (cntOf la lo n) 16 := by omega
  obtain ⟨hok, hleft⟩ := one_left _ hone hc1
  have hmn := offOf_cnt_le la lo n 16
  have hsorted := sorted_at la wa0 lo n 0 (by omega) (by omega) (by rw [hwa]; omega)
  inflate_facts
  inflate_to_incomplete
  refine runs_if_false (by simp only [hd1]; decide) ?_
  inflate_sort
  have hsym' : n ≤ if 2 = 0 then 19 else if 2 = 1 then 288 else 32 := by simpa using hsym
  have hwa' : (workArr la lo (cntOf la lo n) wa0 n).size = nw := by rw [workArr_size, hwa]
  have hE2 : 2 ≤ enoughOf 2 := by decide
  refine runs_if_false rfl ?_
  refine Runs.bind (Yields.runs (Yields.pure F (1 : Int32) _) (fun _ _ => trivial)) ?_
  refine runs_if_false rfl ?_
  refine Runs.bind (Yields.runs (Yields.pure F (1 : Int32) _) (fun _ _ => trivial)) ?_
  extract_lets
  refine runs_if_false rfl ?_
  refine Runs.bind (a := Int32.ofNat (enoughOf 2)) (Yields.runs (fun _ _ => rfl) (fun _ _ => trivial)) ?_
  refine runs_if_false ?_ ?_
  · simp (config := { zetaDelta := true }) only [rootOf_def, hroot, i32_lit, i32_shl 1 1 (by decide),
      Nat.one_mul, i32_le (2 ^ 1) (enoughOf 2) (by decide) (by decide),
      show 2 ^ 1 ≤ enoughOf 2 by decide, decide_true, Bool.not_true]
  refine Runs.bind (runs_loop_pass (one_loop_runs (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n))
    (cntOf la lo n) hb1 hd1 hroot hc1 hc t ts (workArr la lo (cntOf la lo n) wa0 n) nw
    (selOf 2 (workArr la lo (cntOf la lo n) wa0 n)).1 (selOf 2 (workArr la lo (cntOf la lo n) wa0 n)).2.1
    (selOf 2 (workArr la lo (cntOf la lo n) wa0 n)).2.2 la nl lo (enoughOf 2) F P N Fr
    hwa' hnw (by omega) (by simp [selOf]) rfl (by have := hsorted.1; omega)
    (fun hle => sel_heb 2 _ _ n hsorted.1 hsym' hle)
    (sel_size 2 _ (by omega)).1 (sel_size 2 _ (by omega)).2
    (sel_ent 2 (by decide) _ 0 n hsorted.1 hn hsym').1 (sel_ent 2 (by decide) _ 0 n hsorted.1 hn hsym').2
    rfl htp htl hE2 (by decide) (by omega) hN hF hFr hla hnl)
    ?_ ?_ ?_ ?_ ?_ ?_ ?_) ?_
  · simp (config := { zetaDelta := true }) only [enc, start, paramsOf, rootOf_def, hroot, i32_lit, u32_lit,
      i32_shl 1 1 (by decide), Nat.one_mul] <;> rfl
  · rfl
  · simp (config := { zetaDelta := true }) only [selOf] <;> rfl
  · simp (config := { zetaDelta := true }) only [selOf] <;> rfl
  · rfl
  · simp (config := { zetaDelta := true }) only [paramsOf, rootOf_def, hroot, i32_lit,
      i32_shl 1 1 (by decide), Nat.one_mul, mask_eq _ (show 1 ≤ 15 by decide)]
  · rfl
  split
  rename_i heq
  cases heq
  split
  rename_i heq
  cases heq
  extract_lets
  have hrun : run (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n) 1 =
      step (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n))
        (start (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n)) := rfl
  have hno : ¬ (start (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n))
      (cntOf la lo n)).Opening (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) := by
    simp [St.Opening, St.done', St.cnt', start, paramsOf, hb1, hd1, hc1]
  have hst : (run (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n) 1).huff = 1 ∧
      (run (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n) 1).len = 1 ∧
      (run (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n) 1).drop = 0 ∧
      (run (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n) 1).next = ts := by
    rw [hrun]
    simp only [step, hno, false_and, ↓reduceIte]
    simp [start, St.len', St.cnt', paramsOf, hb1, hd1, hc1, bincr]
  obtain ⟨h1, h2, h3, h4⟩ := hst
  rw [h1, h2, h3, h4]
  refine runs_if_true rfl ?_
  refine Runs.bind (Yields.runs (code_pack_yields 64 1 0 F (by decide) (by decide) (by decide) _)
    (fun _ _ => trivial)) ?_
  have hv : pack 64 1 0 < 2 ^ 31 := by decide
  rw [cast_u32_i32 1, i32_add]
  refine Runs.bind (table_set_runs t P ts N (ts + 1) (pack 64 1 0) F _ Fr htp htl hN (by omega) (by omega) hv hFr) ?_
  split
  rename_i heq
  cases heq
  have hu : (run (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) (cntOf la lo n) 1).used = 2 := by
    rw [hrun]
    simp only [step, hno, ↓reduceIte]
    simp [start, paramsOf, hroot]
  refine runs_of_eq (Runs.pure _ _ _) ?_
  rw [rootOf_def, hroot, hu]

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

/-- The spec's check accepts the counts that ask for no more codes than there
are and leave none unused, or that form a distance code of one length-1 code. With `inflate_table_runs` and the theorems above, of lengths
not all zero these are the ones `inflate_table` builds a table for; lengths
all zero it refuses, where `inflate_table` builds `inflate_table_empty`'s
table. -/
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

/-! ## What the spec decodes where the tables mark an invalid code -/

/-- A symbol `Huffman.decode` returns has a length, and so a nonzero count. -/
theorem decode_counts (la : Array UInt16) (lo n : Nat) (input out : ByteArray) (pos w x : Nat) (st : Zlib.State)
    (hok : (Huffman.ofLengths (lensOf la lo n)).decode ⟨input, w⟩ ⟨pos, out⟩ = .ok (x, st)) :
    x < n ∧ 1 ≤ la[lo + x]!.toNat ∧ la[lo + x]!.toNat ≤ 15 ∧ 0 < cntOf la lo n la[lo + x]!.toNat ∧
      readMsb input pos la[lo + x]!.toNat = code (lensOf la lo n) x := by
  obtain ⟨hx, h1, h15, -, hr, -⟩ := decode_sound (lensOf la lo n) input pos out x st hok
  rw [lensOf_size] at hx
  rw [lensOf_get la lo n x hx] at h1 h15 hr
  exact ⟨hx, h1, h15, by have := cntOf_lt la lo x n hx; omega, hr⟩

/-- With no lengths, `Huffman.decode` never returns a symbol. -/
theorem empty_decodes (la : Array UInt16) (lo n : Nat) (hM0 : down (cntOf la lo n) 15 = 0)
    (input out : ByteArray) (pos w x : Nat) (st : Zlib.State) :
    (Huffman.ofLengths (lensOf la lo n)).decode ⟨input, w⟩ ⟨pos, out⟩ ≠ .ok (x, st) := by
  intro hok
  obtain ⟨-, h1, h15, hc, -⟩ := decode_counts la lo n input out pos w x st hok
  have := (down_spec (cntOf la lo n) 15).2 _ (by omega) h15
  omega

/-- For one length-1 code, the root entry at a 0 bit holds the code's symbol,
which `Huffman.decode` returns on a 0 bit; on a 1 bit it returns none. -/
theorem one_decodes (la : Array UInt16) (lo n R0 ts : Nat) (wa0 : Array UInt16) (hn : n < 2 ^ 16)
    (hw : n ≤ wa0.size) (hone : offOf (cntOf la lo n) 16 = 1) (hc1 : cntOf la lo n 1 = 1) :
    ∃ s, s < n ∧ (lensOf la lo n)[s]! = 1 ∧
      tabOf 2 R0 ts la lo n wa0 ts = some (pack (symEnt 2 s).1 1 (symEnt 2 s).2) ∧
      (∀ (input out : ByteArray) (pos w : Nat), bitAt input pos = 0 → pos / 8 < input.size →
        (Huffman.ofLengths (lensOf la lo n)).decode ⟨input, w⟩ ⟨pos, out⟩ = .ok (s, ⟨pos + 1, out⟩)) ∧
      (∀ (input out : ByteArray) (pos w x : Nat) (st : Zlib.State), bitAt input pos = 1 →
        (Huffman.ofLengths (lensOf la lo n)).decode ⟨input, w⟩ ⟨pos, out⟩ ≠ .ok (x, st)) := by
  obtain ⟨hz, hd1, hb1, hroot⟩ := one_facts _ hone hc1
  have hmn := offOf_cnt_le la lo n 16
  obtain ⟨hs, hL⟩ := sorted_at la wa0 lo n 0 hn (by omega) (by omega)
  rw [hb1] at hL
  have hLs : (lensOf la lo n)[(workArr la lo (cntOf la lo n) wa0 n)[0]!.toNat]! = 1 := by
    rw [lensOf_get la lo n _ hs, hL]
  -- A code of length 1 is 0: no other symbol of that length comes first.
  have hcode : ∀ x, x < n → la[lo + x]!.toNat = 1 → code (lensOf la lo n) x = 0 := by
    intro x hx hx1
    have := cntOf_lt la lo x n hx
    rw [hx1] at this
    have hr := rank_eq la lo n 1 x (by omega)
    simp only [code, lensOf_get la lo n x hx, hx1, nextCode, hr]
    simp [firstCode, blCount]
    omega
  refine ⟨_, hs, hLs, ?_, fun input out pos w hb hbits => ?_, fun input out pos w x st hb hok => ?_⟩
  · have hno : ¬ (start (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n))
        (cntOf la lo n)).Opening (paramsOf 2 R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n)) := by
      simp [St.Opening, St.done', St.cnt', start, paramsOf, hb1, hd1, hc1]
    have hent := ent_sym 2 (workArr la lo (cntOf la lo n) wa0 n) 0 (by omega)
    simp only [tabOf, hone]
    show (step _ (start _ _)).tab ts = _
    simp only [step, hno, false_and, ↓reduceIte]
    simp [start, paramsOf, hb1, hroot, Fills, hent]
  · have := decode_canonical (w := w) (lensOf la lo n) _ (by rw [lensOf_size]; exact hs) (by omega) (by rw [hLs]; decide)
      input pos out (by rw [hLs]; simpa using hbits)
      (by rw [hLs, hcode _ hs hL]; simp [readMsb, hb])
    rw [hLs] at this
    exact this
  · obtain ⟨hx, h1, h15, hc, hr⟩ := decode_counts la lo n input out pos w x st hok
    have hx1 : la[lo + x]!.toNat = 1 := by
      by_cases e : la[lo + x]!.toNat = 1
      · exact e
      · have := hz _ (by omega) h15; omega
    rw [hx1, hcode x hx hx1] at hr
    simp [readMsb, hb] at hr

/-- info: 'TranslatedInflateTableEdge.inflate_table_empty' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms inflate_table_empty
/-- info: 'TranslatedInflateTableEdge.inflate_table_oversubscribed' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms inflate_table_oversubscribed
/-- info: 'TranslatedInflateTableEdge.inflate_table_incomplete' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms inflate_table_incomplete
/-- info: 'TranslatedInflateTableEdge.inflate_table_one' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms inflate_table_one
/-- info: 'TranslatedInflateTableEdge.check_ok_iff' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms check_ok_iff
/-- info: 'TranslatedInflateTableEdge.empty_decodes' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms empty_decodes
/-- info: 'TranslatedInflateTableEdge.one_decodes' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms one_decodes

end TranslatedInflateTableEdge
