import Wado.Lemmas
import Std.WP

/-!
# Hoare triples on translations, for `vcgen`

`vcgen` proves a function from the specs of the loops and callees it runs. A
triple here starts at `RunAt m0 F`, one memory and one fuel, and its post keeps
both, as `Returns` does. `returns_of_triple` turns such a triple back into the
`Returns` a caller reads, and `at_spec` turns a callee's run into a spec.
`count_loop_spec` proves a loop that counts from 0 to `N`, given its invariant.
-/

open Std.WP

namespace Wado

/-- The state a translation runs in and leaves: memory `m0`, fuel `F`. -/
def RunAt (m0 : Mem) (F : Nat) : Mem → Nat → Prop := fun mem fu => mem = m0 ∧ fu = F

/-- A triple from `RunAt m0 F` that keeps the memory and fuel says what one run
returns. -/
theorem triple_at_iff {α : Type} {m : M α} {m0 : Mem} {F : Nat} {P : α → Prop} :
    ⦃ RunAt m0 F ⦄ m ⦃ fun r mem fu => P r ∧ mem = m0 ∧ fu = F ⦄ ↔ ∃ r, P r ∧ m m0 F = .ok (r, m0) := by
  constructor
  · intro h
    have h1 := (Triple.iff.mp h) m0 F ⟨rfl, rfl⟩
    simp only [StateT.wp_apply_eq, ReaderT.wp_apply_eq, Except.wp_apply_eq] at h1
    change Lean.Order.pushExcept _ _ (m m0 F) at h1
    revert h1
    generalize m m0 F = e
    cases e with
    | error t => intro h1; simp only [Lean.Order.pushExcept_error, Lean.Order.bot_apply, Lean.Order.bot_prop_eq] at h1
    | ok p =>
      intro h1
      simp only [Lean.Order.pushExcept_ok] at h1
      obtain ⟨r, s'⟩ := p
      obtain ⟨hp, rfl, -⟩ := h1
      exact ⟨r, hp, rfl⟩
  · rintro ⟨r, hp, e⟩
    exact at_spec_of_run e hp
where
  at_spec_of_run {r : α} (e : m m0 F = .ok (r, m0)) (hp : P r) :
      ⦃ RunAt m0 F ⦄ m ⦃ fun r mem fu => P r ∧ mem = m0 ∧ fu = F ⦄ := by
    refine Triple.iff.mpr fun mem fu ⟨e1, e2⟩ => ?_
    subst e1 e2
    simp only [StateT.wp_apply_eq, ReaderT.wp_apply_eq, Except.wp_apply_eq]
    change Lean.Order.pushExcept _ _ (m mem fu)
    rw [e, Lean.Order.pushExcept_ok]
    simpa using hp

/-- What a function returns from every memory `H` admits, from its triple at
each such memory. -/
theorem returns_of_triple {α : Type} {F : Nat} {H : Mem → Prop} {m : M α} {a : α}
    (h : ∀ m0, H m0 → ⦃ RunAt m0 F ⦄ m ⦃ fun r mem fu => r = a ∧ mem = m0 ∧ fu = F ⦄) : Returns F m a H := by
  intro mem hm
  obtain ⟨r, rfl, e⟩ := triple_at_iff.mp (h mem hm)
  exact e

/-- A callee's run at memory `m0` and fuel `F`, as a spec that keeps both. -/
theorem at_spec {α : Type} {m : M α} {c : Prop} {Q : α → Prop} (m0 : Mem) (F : Nat)
    (h : c → ∃ a, Q a ∧ m m0 F = .ok (a, m0)) :
    ⦃ fun mem fu => RunAt m0 F mem fu ∧ c ⦄ m ⦃ fun r mem fu => Q r ∧ RunAt m0 F mem fu ⦄ := by
  refine Triple.iff.mpr fun mem fu ⟨⟨e1, e2⟩, hc⟩ => ?_
  subst e1 e2
  obtain ⟨a, hq, e⟩ := h hc
  simp only [StateT.wp_apply_eq, ReaderT.wp_apply_eq, Except.wp_apply_eq]
  change Lean.Order.pushExcept _ _ (m mem fu)
  rw [e, Lean.Order.pushExcept_ok]
  exact ⟨hq, rfl, rfl⟩

/-- A `Wado.loop` whose every pass keeps `Inv` and either lowers `μ` or leaves
with `Q`, started below the fuel. -/
theorem loop_spec {σ : Type} (s : σ) (body : σ → M (Step σ)) (m0 : Mem) (F : Nat)
    (Inv : σ → Prop) (μ : σ → Nat) (Q : Nat × σ → Prop) (h0 : Inv s) (hμ : μ s < F)
    (hstep : ∀ t, Inv t → ⦃ RunAt m0 F ⦄ body t ⦃ fun r mem fu =>
      (match r with | .next t' => Inv t' ∧ μ t' < μ t | .done e t' => Q (e, t')) ∧ mem = m0 ∧ fu = F ⦄) :
    ⦃ RunAt m0 F ⦄ Wado.loop s body ⦃ fun r mem fu => Q r ∧ mem = m0 ∧ fu = F ⦄ := by
  have key : ∀ G t, Inv t → μ t < G → ∃ r, Q r ∧ loopN body G t m0 F = .ok (r, m0) := by
    intro G
    induction G with
    | zero => intro t _ h; omega
    | succ G ih =>
      intro t ht hG
      obtain ⟨r, hr, e⟩ := triple_at_iff.mp (hstep t ht)
      have hb : ∀ {β : Type} (f : Step σ → M β), (body t >>= f) m0 F = f r m0 F := fun f => by
        show (do let (a, s) ← body t m0 F; f a s F : Except Trap _) = _
        rw [e]; rfl
      simp only [loopN, hb]
      cases r with
      | next t' => exact ih t' hr.1 (by omega)
      | done ex t' => exact ⟨_, hr, rfl⟩
  obtain ⟨r, hr, e⟩ := key F s h0 hμ
  exact triple_at_iff.mpr ⟨r, hr, e⟩

theorem i32_toNat_ofNat (k : Nat) (hk : k < 2 ^ 32) : (Int32.ofNat k).toBitVec.toNat = k := by
  rw [show (Int32.ofNat k).toBitVec.toNat = k % 2 ^ 32 from rfl, Nat.mod_eq_of_lt hk]

theorem i32_ofNat_toNat (k : Int32) : Int32.ofNat k.toBitVec.toNat = k := by
  apply Int32.toBitVec_inj.mp; simp

/-- A `Wado.loop` counting `i` from 0 up to `N` beside its other locals `a`,
kept by `Inv i a`. -/
theorem count_loop_spec {α : Type} (N : Nat) (hN : N < 2 ^ 31) (m0 : Mem) (F : Nat) (hF : N < F)
    (Inv : Nat → α → Prop) (a0 : α) (h0 : Inv 0 a0) (body : α × Int32 → M (Step (α × Int32)))
    (hstep : ∀ i a, i ≤ N → Inv i a → ⦃ RunAt m0 F ⦄ body (a, Int32.ofNat i) ⦃ fun r mem fu =>
      (match r with
       | .next (a', j) => i < N ∧ j = Int32.ofNat (i + 1) ∧ Inv (i + 1) a'
       | .done _ (a', _) => Inv N a') ∧ mem = m0 ∧ fu = F ⦄) :
    ⦃ RunAt m0 F ⦄ Wado.loop (a0, 0) body ⦃ fun r mem fu => Inv N r.2.1 ∧ mem = m0 ∧ fu = F ⦄ := by
  refine loop_spec _ _ m0 F (fun (t : α × Int32) => ∃ i, i ≤ N ∧ t.2 = Int32.ofNat i ∧ Inv i t.1)
    (fun t => N - t.2.toBitVec.toNat) (fun (r : Nat × (α × Int32)) => Inv N r.2.1) ⟨0, by omega, rfl, h0⟩
    (by show N - (Int32.ofNat 0).toBitVec.toNat < F; rw [i32_toNat_ofNat 0 (by omega)]; omega) ?_
  rintro ⟨a, _⟩ ⟨i, hi, rfl, hinv⟩
  obtain ⟨r, hr, e⟩ := triple_at_iff.mp (hstep i a hi hinv)
  refine triple_at_iff.mpr ⟨r, ?_, e⟩
  match r, hr with
  | .next (a', j), ⟨hiN, hj, hinv'⟩ =>
    subst hj
    exact ⟨⟨i + 1, by omega, rfl, hinv'⟩, by rw [i32_toNat_ofNat _ (by omega), i32_toNat_ofNat _ (by omega)]; omega⟩
  | .done _ (a', _), hinv' => exact hinv'

/-- `g` folded over `0, …, n - 1` from `b`. -/
def foldTo {β : Type} (g : β → Nat → β) (b : β) (n : Nat) : β := (List.range n).foldl g b

theorem foldTo_succ {β : Type} (g : β → Nat → β) (b : β) (n : Nat) :
    foldTo g b (n + 1) = g (foldTo g b n) n := by
  simp [foldTo, List.range_succ]

/-- Closes what `vcgen` leaves of a counted loop's pass: the guards, the index
bounds the callee specs ask for, and the invariant one pass keeps. -/
macro "wado_vc" : tactic => `(tactic| (
  all_goals try simp +zetaDelta only [RunAt] at *
  all_goals try simp (disch := omega) only [i32_lit, i32_lt, i32_add, Bool.not_eq_true', Bool.not_eq_eq_eq_not,
    Bool.not_true, Bool.not_false, decide_eq_false_iff_not, decide_eq_true_eq, Classical.not_not,
    i32_toNat_ofNat] at *
  all_goals first
    | exact (‹_ = _ ∧ _›).1
    | exact (‹_ = _ ∧ _›).2
    | omega
    | (rw [foldTo_succ]; done)
    | (congr 1; omega)
    | rfl))

end Wado
