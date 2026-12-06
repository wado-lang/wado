import TranslatedInflateCodesRun

/-!
# `read_dynamic_tables` reads the spec's `dynamicTables`
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateTable TranslatedInflateTableRun
  TranslatedInflateTableMain TranslatedInflateTableHuffman

namespace TranslatedInflateDynamic

/-! ## Where a table lies -/

/-- The loop writes only between where its table starts and where the entries
it has used end. -/
theorem run_dom (p : Params) (cnt : Nat → Nat) : ∀ i,
    p.ts ≤ (run p cnt i).next ∧ (run p cnt i).next + 2 ^ (run p cnt i).curr ≤ p.ts + (run p cnt i).used ∧
      2 ^ p.R ≤ (run p cnt i).used ∧
      ∀ x v, (run p cnt i).tab x = some v → p.ts ≤ x ∧ x < p.ts + (run p cnt i).used
  | 0 => ⟨Nat.le_refl _, by simp [TranslatedInflateTable.run, start], by simp [TranslatedInflateTable.run, start],
      fun x v h => by simp [TranslatedInflateTable.run, start] at h⟩
  | i + 1 => by
    obtain ⟨h1, h2, h3, h4⟩ := run_dom p cnt i
    rw [show TranslatedInflateTable.run p cnt (i + 1) = step p (TranslatedInflateTable.run p cnt i) from rfl]
    generalize TranslatedInflateTable.run p cnt i = s at h1 h2 h3 h4 ⊢
    have hlow : bincr s.huff s.len % 2 ^ p.R < 2 ^ p.R := Nat.mod_lt _ (Nat.two_pow_pos _)
    have hc := Nat.two_pow_pos s.curr
    by_cases ho : s.Opening p
    · simp only [step, ho, true_and, ↓reduceIte]
      generalize 2 ^ subBits _ _ _ _ _ = c'
      refine ⟨by omega, by omega, by omega, fun x v h => ?_⟩
      split at h
      · omega
      · split at h
        · rename_i hx
          obtain ⟨a, b, -⟩ := hx
          omega
        · have := h4 x v h; omega
    · simp only [step, ho, false_and, ↓reduceIte]
      refine ⟨h1, h2, h3, fun x v h => ?_⟩
      split at h
      · rename_i hx
        obtain ⟨a, b, -⟩ := hx
        omega
      · exact h4 x v h

/-! ## What `inflate_table` builds, by the counts -/

open TranslatedInflateTablePre TranslatedInflateTableSort TranslatedInflateTableEdge TranslatedInflateDecode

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

theorem Tbl.forget {P N : Nat} {f : Nat → Option Nat} {Fr : Mem → Prop} {mem : Mem} (h : Tbl P N f Fr mem) :
    Tbl P N (fun _ => none) Fr mem := by
  obtain ⟨h1, h2, h3, -, h5⟩ := h
  exact ⟨h1, h2, h3, fun _ _ e => absurd e (by simp), h5⟩

/-- The spec's check accepts the counts, for a distance code where `dist`. -/
def CheckOk (dist : Bool) (c : Nat → Nat) : Prop :=
  (∀ D, D ≤ 15 → 0 ≤ lft c D) ∧ (lft c 15 = 0 ∨ (dist = true ∧ offOf c 16 = 1 ∧ c 1 = 1))

/-- What `inflate_table` leaves: for a complete code the table `tabOf` holds;
with no length, the invalid entries of `inflate_table_empty`; for the distance
code of one length-1 code, `inflate_table_one`'s; otherwise -1, writing
nothing, where the spec's check fails. -/
def TabOut (ct R0 ts : Nat) (la : Array UInt16) (lo n : Nat) (t : Table) (wa0 : Array UInt16) (nw P N : Nat)
    (Fr : Mem → Prop) : (Int32 × Int32 × Int32) × Table × L16 → Mem → Prop
  | (r, t', wa'), mem => t' = t ∧
    ((Complete ct R0 la lo n wa0 ∧
        r = (0, Int32.ofNat (rootOf R0 (cntOf la lo n)),
          Int32.ofNat ts + Int32.ofNat (run (paramsOf ct R0 ts (cntOf la lo n) (workArr la lo (cntOf la lo n) wa0 n))
            (cntOf la lo n) (offOf (cntOf la lo n) 16)).used) ∧
        wa' = { repr := workArr la lo (cntOf la lo n) wa0 n, used := Int32.ofNat nw } ∧
        Tbl P N (tabOf ct R0 ts la lo n wa0) Fr mem) ∨
      (offOf (cntOf la lo n) 16 = 0 ∧ r = (0, 1, Int32.ofNat ts + 2) ∧
        Tbl P N (fun j => if j = ts + 1 then some invalid else if j = ts then some invalid else none) Fr mem) ∨
      (ct = 2 ∧ offOf (cntOf la lo n) 16 = 1 ∧ cntOf la lo n 1 = 1 ∧ r.1 = 0 ∧ Tbl P N (fun _ => none) Fr mem) ∨
      (¬ CheckOk (ct = 2) (cntOf la lo n) ∧ 0 < offOf (cntOf la lo n) 16 ∧ r.1 = -1 ∧
        Tbl P N (fun _ => none) Fr mem))

theorem inflate_table_cases (ct : Nat) (hct : ct ≤ 2) (la : Array UInt16) (nl lo n : Nat) (t : Table) (ts R0 : Nat)
    (wa0 : Array UInt16) (nw F P N : Nat) (Fr : Mem → Prop)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) (hin : lo + n ≤ nl) (hn : n < 2 ^ 15)
    (hl16 : ∀ s, s < n → la[lo + s]!.toNat < 16)
    (hsym : n ≤ if ct = 0 then 19 else if ct = 1 then 288 else 32)
    (hwa : wa0.size = nw) (hnw : nw < 2 ^ 31) (hnn : n ≤ nw) (hR0 : R0 ≤ 15)
    (hcall : Caller ct R0 n (down (cntOf la lo n) 15))
    (htp : t.block.ptr = Int32.ofNat P) (htl : t.len = Int32.ofNat N) (hEN : ts + enoughOf ct ≤ N)
    (hN : N < 2 ^ 31) (hF : 2 ^ 16 < F) (hFr : Framed P ts N Fr) :
    Reaches F («core:zlib/inflate_table» (Int32.ofNat ct) { repr := la, used := Int32.ofNat nl } (Int32.ofNat lo)
        (Int32.ofNat n) t (Int32.ofNat ts) (Int32.ofNat R0) { repr := wa0, used := Int32.ofNat nw })
      (Tbl P N (fun _ => none) Fr) (TabOut ct R0 ts la lo n t wa0 nw P N Fr) := by
  have hE598 : 598 ≤ enoughOf ct := by simp only [enoughOf]; split <;> (try split) <;> decide
  by_cases h0 : offOf (cntOf la lo n) 16 = 0
  · have hM0 := (down_zero_iff _).2 h0
    refine (inflate_table_empty ct la nl lo n t ts R0 wa0 nw F P N Fr (fun _ => none) hla hnl hin hn hl16 hR0 hM0
      htp htl (by omega) hN hF hFr).reaches.mono (fun _ h => h) ?_
    rintro _ mem ⟨rfl, hm⟩
    exact ⟨rfl, .inr (.inl ⟨h0, rfl, hm⟩)⟩
  have hpos : 0 < offOf (cntOf la lo n) 16 := by omega
  by_cases hbad : ∃ D, D ≤ 15 ∧ lft (cntOf la lo n) D < 0
  · obtain ⟨D, hD, hDn⟩ := hbad
    obtain ⟨j0, hj1, hj0, hok, hj⟩ := lft_first _ D hDn
    refine (inflate_table_oversubscribed ct la nl lo n t ts R0 _ F _ hla hnl hin hn hl16 hR0 hpos j0 hj1
      (by omega) hok hj hF).reaches.mono (fun _ h => h) ?_
    rintro _ mem ⟨rfl, hm⟩
    exact ⟨rfl, .inr (.inr (.inr ⟨fun ⟨h, _⟩ => by have := h j0 (by omega); omega, hpos, rfl, hm⟩))⟩
  have hok : ∀ D, D ≤ 15 → 0 ≤ lft (cntOf la lo n) D := fun D hD =>
    Int.not_lt.mp fun h => hbad ⟨D, hD, h⟩
  by_cases hzero : lft (cntOf la lo n) 15 = 0
  · refine (inflate_table_runs ct hct la nl lo n t ts R0 wa0 nw F P N Fr hla hnl hin hn hl16 hsym hwa hnw hnn hR0
      hpos hok hzero hcall htp htl hEN hN hF hFr).reaches.mono (fun _ h => h) ?_
    rintro _ mem ⟨rfl, hm⟩
    exact ⟨rfl, .inl ⟨⟨by omega, hl16, hsym, by omega, hpos, hok, hzero, hcall⟩, rfl, rfl, hm⟩⟩
  have hleft : 0 < lft (cntOf la lo n) 15 := by have := hok 15 (Nat.le_refl _); omega
  by_cases hone : ct = 2 ∧ down (cntOf la lo n) 15 = 1
  · obtain ⟨rfl, hd⟩ := hone
    obtain ⟨hone, hc1⟩ := (one_code_iff _ hleft).1 hd
    refine (inflate_table_one la nl lo n t ts R0 wa0 nw F P N Fr hla hnl hin hn hl16 (by simpa using hsym) hwa hnw
      hnn hR0 hone hc1 htp htl hEN hN hF hFr).reaches.mono (fun _ h => h) ?_
    rintro _ mem ⟨rfl, hm⟩
    exact ⟨rfl, .inr (.inr (.inl ⟨rfl, hone, hc1, rfl, Tbl.forget hm⟩))⟩
  · refine (inflate_table_incomplete ct la nl lo n t ts R0 _ F _ hla hnl hin hn hl16 hR0 hpos hok hleft hone
      (by omega) hF).reaches.mono (fun _ h => h) ?_
    rintro _ mem ⟨rfl, hm⟩
    refine ⟨rfl, .inr (.inr (.inr ⟨fun ⟨_, h⟩ => ?_, hpos, rfl, hm⟩))⟩
    rcases h with h | ⟨h2, ho, hc1⟩
    · omega
    · exact hone ⟨by simpa using h2, (one_code_iff _ hleft).2 ⟨ho, hc1⟩⟩

end TranslatedInflateDynamic
