import TranslatedInflateTableRun

/-!
# The loop over `passBody`, start to end, writes the model's table

`TranslatedInflateTableRun.pass_runs` at every pass of `run`, its hypotheses
derived from `run_at` and `run_layout` for a complete code.
-/

open Wado Translated TranslatedInflateTable TranslatedInflateTableRun

namespace TranslatedInflateTableLoop

theorem run_cnt_le (p : Params) (cnt : Nat → Nat) (k : Nat) : ∀ i, (run p cnt i).cnt k ≤ cnt k
  | 0 => Nat.le_refl _
  | i + 1 => by
    have := run_cnt_le p cnt k i
    show (run p cnt i).cnt' k ≤ cnt k
    unfold St.cnt'
    split <;> omega

/-- The pass at the last code takes it and ends the loop. -/
theorem run_done_last {p : Params} {n : Nat} (h : Codes p (n + 1)) (cnt : Nat → Nat)
    (hcnt : ∀ k, 1 ≤ k → cnt k = rem p.l (n + 1) 0 k) : (run p cnt n).done' p = true := by
  obtain ⟨-, hl, -, -, hc⟩ := run_at h cnt hcnt n (by omega)
  have h1 : 1 ≤ p.l n := Nat.le_trans h.first (by simpa using h.mono.le n 0 (by omega))
  have hr := rem_succ p.l (n + 1) n (p.l n) (by omega)
  rw [rem_end] at hr
  have hc1 : (run p cnt n).cnt (p.l n) = 1 := by rw [hc _ h1, hr]; simp
  have hlast : p.l n = p.M := by simpa using h.last
  rw [hlast] at hc1 hl
  simp [St.done', St.cnt', hl, hc1]

theorem run_used_le {p : Params} {n : Nat} (h : Codes p (n + 1)) (hfull : seqCode p.l n + 1 = 2 ^ p.M)
    (hR0 : p.l 0 ≤ p.R) (hR32 : p.R < 32) (cnt : Nat → Nat)
    (hcnt : ∀ k, 1 ≤ k → cnt k = rem p.l (n + 1) 0 k) :
    ∀ i, i ≤ n + 1 → (run p cnt i).used ≤ 2 ^ p.R + subSum p.l (n + 1) p.R (n + 1) := by
  have hfull' : seqCode p.l (n + 1 - 1) + 1 = 2 ^ p.M := by simpa using hfull
  have below : ∀ i, i < n + 1 → (run p cnt i).used ≤ 2 ^ p.R + subSum p.l (n + 1) p.R (n + 1) := by
    intro i hi
    obtain ⟨ha, hb⟩ := run_layout h hfull' hR0 hR32 cnt hcnt i hi
    by_cases hiR : p.l i ≤ p.R
    · rw [(ha hiR).2.2.2.2]; omega
    · rw [(hb (by omega)).2.2.2.1]
      have := subSum_mono p.l (n + 1) p.R (n - i) (i + 1)
      rw [show i + 1 + (n - i) = n + 1 by omega] at this
      omega
  intro i hi
  by_cases hin : i < n + 1
  · exact below i hin
  · rw [show i = n + 1 by omega]
    have hno : ¬ (run p cnt n).Opening p := fun ho => by
      have := run_done_last h cnt hcnt
      rw [ho.1] at this
      exact absurd this (by decide)
    show (if (run p cnt n).Opening p then _ else (run p cnt n).used) ≤ _
    simp only [hno, ↓reduceIte]
    exact below n (by omega)

/-- The loop over `passBody`, from its start to its end, writes the table the
model's `run` holds after the last code. -/
theorem main_loop_runs (p : Params) (n : Nat) (h : Codes p (n + 1)) (hfull : seqCode p.l n + 1 = 2 ^ p.M)
    (hR0 : p.l 0 ≤ p.R) (hM15 : p.M ≤ 15) (hR15 : p.R ≤ 15) (cnt : Nat → Nat)
    (hcnt : ∀ k, 1 ≤ k → cnt k = rem p.l (n + 1) 0 k) (hcnt16 : ∀ k, cnt k < 2 ^ 16)
    (t : Table) (ts : Nat) (wa : Array UInt16) (nw mv : Nat) (ea ba la : Array UInt16)
    (nl off E F P N : Nat) (Fr : Mem → Prop)
    (hwa : wa.size = nw) (hnw : nw < 2 ^ 31) (hm : n + 1 ≤ nw) (hmv : mv < 2 ^ 15)
    (hent : ∀ i, i ≤ n → p.ent i = entOf wa ea ba mv i) (hw : ∀ i, i ≤ n → wa[i]!.toNat < 2 ^ 15)
    (heb : ∀ i, i ≤ n → mv ≤ wa[i]!.toNat → wa[i]!.toNat - mv < ea.size ∧ wa[i]!.toNat - mv < ba.size)
    (hea' : ea.size < 2 ^ 31) (hba' : ba.size < 2 ^ 31)
    (hop : ∀ i, i ≤ n → (p.ent i).1 < 256) (hval : ∀ i, i ≤ n → (p.ent i).2 < 2 ^ 15)
    (hts : p.ts = ts) (htp : t.block.ptr = Int32.ofNat P) (htl : t.len = Int32.ofNat N)
    (hE : 2 ^ p.R + subSum p.l (n + 1) p.R (n + 1) ≤ E) (hE15 : E < 2 ^ 15) (hEN : ts + E ≤ N)
    (hN : N < 2 ^ 31) (hF : 2 ^ 16 < F) (hnF : n + 1 < F) (hFr : Framed P ts N Fr)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31)
    (hlens : ∀ i, i ≤ n → off + wa[i]!.toNat < nl ∧ p.l i = la[off + wa[i]!.toNat]!.toNat) :
    Runs F (Wado.loop (enc t (start p cnt)) (passBody { repr := la, used := Int32.ofNat nl }
        (Int32.ofNat off) (Int32.ofNat ts) { repr := wa, used := Int32.ofNat nw } (Int32.ofNat p.R) (Int32.ofNat p.M)
        { repr := ba, used := Int32.ofNat ba.size } { repr := ea, used := Int32.ofNat ea.size } (Int32.ofNat mv)
        (UInt32.ofNat (2 ^ p.R - 1)) (Int32.ofNat E)))
      (0, enc t (run p cnt (n + 1))) (Tbl P N (fun _ => none) Fr) (Tbl P N (run p cnt (n + 1)).tab Fr) := by
  have hfull' : seqCode p.l (n + 1 - 1) + 1 = 2 ^ p.M := by simpa using hfull
  have hlast : p.l n = p.M := by simpa using h.last
  have hR32 : p.R < 32 := by omega
  have hRE : 2 ^ p.R ≤ E := by omega
  refine loop_runs _ _ (fun i => enc t (run p cnt i)) (fun i => Tbl P N (run p cnt i).tab Fr) _ (n + 1) F 0 _
    rfl hnF ?_ ?_
  · intro i hi
    obtain ⟨hs, hl, hh, hd, hc⟩ := run_at h cnt hcnt i hi
    obtain ⟨ha, hb⟩ := run_layout h hfull' hR0 hR32 cnt hcnt i hi
    have h1 : 1 ≤ p.l i := Nat.le_trans h.first (by simpa using h.mono.le i 0 (by omega))
    have hlM := h.le_M i hi
    have hr := rem_succ p.l (n + 1) i (p.l i) hi
    simp only [↓reduceIte] at hr
    have hcl : (run p cnt i).cnt (p.l i) = 1 + rem p.l (n + 1) (i + 1) (p.l i) := by rw [hc _ h1, hr]
    have hcnt' : (run p cnt i).cnt' (run p cnt i).len = rem p.l (n + 1) (i + 1) (p.l i) := by
      simp only [St.cnt', hl, ↓reduceIte, hcl]; omega
    have hmore : rem p.l (n + 1) (i + 1) (p.l i) = 0 → p.l i ≠ p.M → i + 1 ≤ n := by
      intro _ hne
      by_cases hin : i + 1 ≤ n
      · exact hin
      · rw [show i = n by omega] at hne; exact absurd hlast hne
    have hu := run_used_le h hfull hR0 hR32 cnt hcnt i (by omega)
    have hu' := run_used_le h hfull hR0 hR32 cnt hcnt (i + 1) (by omega)
    have hspan : ts ≤ (run p cnt i).next ∧ ts ≤ (run p cnt i).next + 2 ^ (run p cnt i).curr ∧
        (run p cnt i).next + 2 ^ (run p cnt i).curr ≤ ts + E := by
      by_cases hiR : p.l i ≤ p.R
      · obtain ⟨-, hn, hc', -, -⟩ := ha hiR
        rw [hn, hc']; omega
      · obtain ⟨-, -, -, -, he, hnx⟩ := hb (by omega)
        refine ⟨hts ▸ Nat.le_trans (Nat.le_add_right _ _) hnx, ?_⟩
        rw [he]; omega
    have hlay : (run p cnt i).drop ≤ (run p cnt i).len ∧ (run p cnt i).len - (run p cnt i).drop ≤ (run p cnt i).curr ∧
        (run p cnt i).curr ≤ 15 ∧ (run p cnt i).low < 2 ^ 32 ∧
        ((run p cnt i).drop = 0 ∨ (run p cnt i).drop = p.R) := by
      rw [hl]
      by_cases hiR : p.l i ≤ p.R
      · obtain ⟨hd0, -, hc', hlo, -⟩ := ha hiR
        rw [hd0, hc', hlo]; omega
      · obtain ⟨hdR, hlo, hc', -⟩ := hb (by omega)
        obtain ⟨hre1, hre2, -⟩ := runEnd_spec h.mono p.R (n - i) i (by omega) (by omega)
        have hmo := h.mono.le (runEnd p.l (n + 1) p.R i - i) i (by omega)
        rw [show i + (runEnd p.l (n + 1) p.R i - i) = runEnd p.l (n + 1) p.R i by omega] at hmo
        have := h.le_M _ hre2
        have hrv := rev_lt p.R (pre p.l p.R i)
        have : 2 ^ p.R ≤ 2 ^ 32 := Nat.pow_le_pow_right (by decide) (by omega)
        rw [hdR, hc', hlo]; omega
    obtain ⟨hdl, hcur, hc15, hlow32, hdropR⟩ := hlay
    have hlen' : (run p cnt i).len' p ≤ p.M := by
      unfold St.len'
      split
      · rename_i hc0
        rw [hcnt', hl] at hc0
        rw [hs]
        exact h.le_M (i + 1) (by have := hmore hc0.1 hc0.2; omega)
      · rw [hl]; exact hlM
    have hcntS : ∀ k, (run p cnt i).cnt k < 2 ^ 16 := fun k =>
      Nat.lt_of_le_of_lt (run_cnt_le p cnt k i) (hcnt16 k)
    have hcntS' : ∀ k, (run p cnt i).cnt' k < 2 ^ 16 := by
      intro k
      have := hcntS k
      unfold St.cnt'
      split <;> omega
    exact pass_runs p (run p cnt i) t ts wa nw mv ea ba la nl off E F P N Fr hd hwa hnw (by omega) hmv
      (by rw [hs]; exact hent i (by omega)) (by rw [hs]; exact hw i (by omega))
      (by rw [hs]; exact heb i (by omega)) hea' hba' (by omega) (by omega) hM15 hR15 hlow32 hlen' hdropR hts htp
      htl (Nat.le_trans hu' hE) (by omega) (by omega) (fun _ => ⟨hspan.2.1, by omega⟩) hdl hcur hc15
      (by rw [hh, hl]; exact rev_lt _ _) (by omega) hN (by rw [hs]; exact hop i (by omega))
      (by rw [hs]; exact hval i (by omega)) hF hspan.1 hFr hcntS (by rw [hl, hcl]; omega) hcntS' hla hnl
      (fun h0 hne => by
        rw [hcnt'] at h0
        rw [hl] at hne
        rw [hs]
        have hi1 := hmore h0 hne
        obtain ⟨ho1, ho2⟩ := hlens (i + 1) hi1
        exact ⟨by omega, ho1, ho2, by omega⟩)
  · have hdn : (run p cnt (n + 1)).done = true := run_done_last h cnt hcnt
    unfold passBody «core:zlib/inflate_table$loop_7» enc
    simp only [hdn, Bool.not_true, Bool.not_false, ↓reduceIte]
    exact Runs.pure _ _ _

/-- info: 'TranslatedInflateTableLoop.main_loop_runs' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms main_loop_runs

end TranslatedInflateTableLoop
