import TranslatedInflateTableRun

/-!
# What `inflate_table` computes before its main loop

The counts of each length, the longest and shortest lengths, the check that the
lengths form a code, the offsets of each length, and the symbols sorted by
length.
-/

open Wado Translated TranslatedInflateTable TranslatedInflateTableRun

namespace TranslatedInflateTablePre

/-! ## The counts of each length -/

/-- How many of the first `i` symbols have length `k`. -/
def cntOf (la : Array UInt16) (off i k : Nat) : Nat :=
  ((List.range i).filter (fun s => la[off + s]!.toNat = k)).length

theorem cntOf_succ (la : Array UInt16) (off i k : Nat) :
    cntOf la off (i + 1) k = cntOf la off i k + if la[off + i]!.toNat = k then 1 else 0 := by
  simp only [cntOf, List.range_succ, List.filter_append, List.length_append, List.filter_cons,
    List.filter_nil]
  split <;> simp_all

theorem cntOf_le (la : Array UInt16) (off i k : Nat) : cntOf la off i k ≤ i := by
  have := List.length_filter_le (fun s => decide (la[off + s]!.toNat = k)) (List.range i)
  simpa [cntOf] using this

theorem filled_yields (F : Nat) (H : Mem → Prop) :
    Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u16>::filled» (Int32.ofNat 16) 0)
      (cntList fun _ => 0) H := by
  intro mem _
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u16>::filled», Builtin.array_new,
    show ¬ Int32.ofNat 16 < 0 by decide, ↓reduceIte, show (Int32.ofNat 16).toInt.toNat = 16 from rfl,
    pure_bind, Builtin.array_fill, Array.size_replicate, Builtin.inside_whole 16 (by decide),
    show (default : UInt16) = 0 from rfl, show ∀ x : UInt16, Slot.write x = x from fun _ => rfl,
    fill_replicate]
  show Except.ok _ = Except.ok _
  congr 2

theorem u16_succ (c : Nat) : UInt16.ofNat c + 1 = UInt16.ofNat (c + 1) := by
  rw [UInt16.ofNat_add]; rfl

set_option linter.unusedVariables false in
/-- One pass of the loop that counts the lengths of the `n` symbols at `off`. -/
theorem count_pass_yields (la : Array UInt16) (nl off n i F : Nat) (H : Mem → Prop)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) (hn : n < 2 ^ 16) (hi : i < n) (hin : off + i < nl)
    (hl : la[off + i]!.toNat < 16) :
    Yields F
      ((fun ((count, «sym$14») : L16 × Int32) => do
        let mut count := count
        let mut «sym$14» := «sym$14»
        if (!(decide («sym$14» < Int32.ofNat n))) then
          return Step.done 0 (count, «sym$14»)
        let «l$15» : Int32 := (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» { repr := la, used := Int32.ofNat nl } (Int32.ofNat off + «sym$14»)) : Int32)
        let («$result_1», «$lent_2») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» count «l$15» ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» count «l$15») + (1 : UInt16))
        count := «$lent_2»
        «sym$14» := («sym$14» + (1 : Int32))
        return Step.next (count, «sym$14»)) (cntList (cntOf la off i), Int32.ofNat i))
      (.next (cntList (cntOf la off (i + 1)), Int32.ofNat (i + 1))) H := by
  simp only [i32_lt i n (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true,
    ↓reduceIte, i32_add]
  refine Yields.bind (get_yields la nl hla hnl (off + i) F hin H) ?_
  simp only [cast_u16_i32]
  refine Yields.bind (cntList_get _ _ F hl H) ?_
  have hc : cntOf la off i la[off + i]!.toNat + 1 < 2 ^ 16 := by
    have := cntOf_le la off i la[off + i]!.toNat; omega
  rw [u16_succ]
  refine Yields.bind (cntList_set _ _ _ F hl H) ?_
  simp only [i32_lit, i32_add]
  refine Yields.pure_of_eq ?_
  congr 3
  funext k
  rw [cntOf_succ]
  by_cases e : k = la[off + i]!.toNat
  · subst e; simp
  · simp [e, Ne.symm e]

/-! ## The longest and shortest lengths -/

/-- The longest length up to `k` that some symbol has, or 0. -/
def down (c : Nat → Nat) : Nat → Nat
  | 0 => 0
  | k + 1 => if c (k + 1) ≠ 0 then k + 1 else down c k

/-- The shortest length from `j` below `mx` that some symbol has, or `mx`. -/
def up (c : Nat → Nat) (mx j : Nat) : Nat :=
  if j < mx ∧ c j = 0 then up c mx (j + 1) else j
termination_by mx - j

theorem down_le (c : Nat → Nat) : ∀ k, down c k ≤ k
  | 0 => Nat.le_refl _
  | k + 1 => by
    have := down_le c k
    simp only [down]; split <;> omega

theorem up_spec (c : Nat → Nat) (mx : Nat) : ∀ d j, mx = j + d → j ≤ up c mx j ∧ up c mx j ≤ mx
  | 0, j, h => by rw [up]; simp only [show ¬ j < mx by omega, false_and, ↓reduceIte]; omega
  | d + 1, j, h => by
    have := up_spec c mx d (j + 1) (by omega)
    rw [up]; split <;> omega

set_option linter.unusedVariables false in
/-- One pass of the loop that finds the longest length, at length `j`. -/
theorem max_pass_yields (c : Nat → Nat) (j F : Nat) (H : Mem → Prop) (hj : j < 16) :
    Yields F
      ((fun (max_len : Int32) => do
        let mut max_len := max_len
        if (!(decide (max_len ≥ (1 : Int32)))) then
          return Step.done 0 (max_len)
        if ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» (cntList c) max_len) != (0 : UInt16)) then
          return Step.done 0 (max_len)
        max_len := (max_len - (1 : Int32))
        return Step.next (max_len)) (Int32.ofNat j))
      (if 1 ≤ j ∧ UInt16.ofNat (c j) = 0 then .next (Int32.ofNat (j - 1)) else .done 0 (Int32.ofNat j)) H := by
  by_cases h1 : 1 ≤ j
  · simp only [ge_iff_le, i32_lit, i32_le 1 j (by decide) (by omega), h1, decide_true, Bool.not_true,
      Bool.false_eq_true, ↓reduceIte, true_and]
    refine Yields.bind (cntList_get c j F hj H) ?_
    by_cases h0 : UInt16.ofNat (c j) = 0
    · simp only [h0, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte, i32_sub j 1 h1]
      exact Yields.pure _ _ _
    · simp only [h0, bne_iff_ne, ne_eq, not_false_eq_true, ↓reduceIte]
      exact Yields.pure _ _ _
  · simp only [ge_iff_le, i32_lit, i32_le 1 j (by decide) (by omega), h1, decide_false, Bool.not_false,
      ↓reduceIte, false_and]
    exact Yields.pure _ _ _

/-- The loop that finds the longest length, from length `K`. -/
theorem max_loop_yields (c : Nat → Nat) (K F : Nat) (H : Mem → Prop) (body : Int32 → M (Step Int32))
    (hK : K < F) (hc : ∀ k, c k < 2 ^ 16)
    (hb : ∀ j, j ≤ K → Yields F (body (Int32.ofNat j))
      (if 1 ≤ j ∧ UInt16.ofNat (c j) = 0 then .next (Int32.ofNat (j - 1)) else .done 0 (Int32.ofNat j)) H) :
    Yields F (Wado.loop (Int32.ofNat K) body) (0, Int32.ofNat (down c K)) H := by
  have hz : ∀ j, UInt16.ofNat (c j) = 0 ↔ c j = 0 := fun j => by
    have := hc j
    constructor
    · intro h
      have := congrArg UInt16.toNat h
      simpa [UInt16.toNat_ofNat', Nat.mod_eq_of_lt (show c j < 2 ^ 16 from hc j)] using this
    · intro h; rw [h]; rfl
  have : ∀ j, j ≤ K → ∀ G, j < G → Yields F (loopN body G (Int32.ofNat j)) (0, Int32.ofNat (down c j)) H := by
    intro j
    induction j with
    | zero =>
      intro hj G hG mem hm
      obtain ⟨G, rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
      have := hb 0 hj mem hm
      simp only [show ¬ 1 ≤ 0 by omega, false_and, ↓reduceIte] at this
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, this]
      rfl
    | succ j ih =>
      intro hj G hG mem hm
      obtain ⟨G, rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
      have := hb (j + 1) hj mem hm
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, down]
      by_cases e : c (j + 1) = 0
      · simp only [(hz _).mpr e, show 1 ≤ j + 1 by omega, and_self, ↓reduceIte, Nat.add_sub_cancel] at this
        rw [this]
        simp only [e, ne_eq, not_true_eq_false, ↓reduceIte]
        exact ih (by omega) G (by omega) mem hm
      · simp only [show ¬ UInt16.ofNat (c (j + 1)) = 0 from fun h => e ((hz _).mp h), and_false,
          ↓reduceIte] at this
        rw [this]
        simp only [e, ne_eq, not_false_eq_true, ↓reduceIte]
        rfl
  exact this K (Nat.le_refl _) F hK

set_option linter.unusedVariables false in
/-- One pass of the loop that finds the shortest length, at length `j` below `mx`. -/
theorem min_pass_yields (c : Nat → Nat) (mx j F : Nat) (H : Mem → Prop) (hmx : mx < 16) (hj : j < 16) :
    Yields F
      ((fun (min_len : Int32) => do
        let mut min_len := min_len
        if (!(decide (min_len < Int32.ofNat mx))) then
          return Step.done 0 (min_len)
        if ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» (cntList c) min_len) != (0 : UInt16)) then
          return Step.done 0 (min_len)
        min_len := (min_len + (1 : Int32))
        return Step.next (min_len)) (Int32.ofNat j))
      (if j < mx ∧ UInt16.ofNat (c j) = 0 then .next (Int32.ofNat (j + 1)) else .done 0 (Int32.ofNat j)) H := by
  by_cases h1 : j < mx
  · simp only [i32_lt j mx (by omega) (by omega), h1, decide_true, Bool.not_true, Bool.false_eq_true,
      ↓reduceIte, true_and]
    refine Yields.bind (cntList_get c j F hj H) ?_
    by_cases h0 : UInt16.ofNat (c j) = 0
    · simp only [h0, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte, i32_lit, i32_add]
      exact Yields.pure _ _ _
    · simp only [h0, bne_iff_ne, ne_eq, not_false_eq_true, ↓reduceIte]
      exact Yields.pure _ _ _
  · simp only [i32_lt j mx (by omega) (by omega), h1, decide_false, Bool.not_false, ↓reduceIte, false_and]
    exact Yields.pure _ _ _

/-- The loop that finds the shortest length, from length `J` below `mx`. -/
theorem min_loop_yields (c : Nat → Nat) (mx J F : Nat) (H : Mem → Prop) (body : Int32 → M (Step Int32))
    (hJ : J ≤ mx) (hF : mx < F) (hc : ∀ k, c k < 2 ^ 16)
    (hb : ∀ j, J ≤ j → j ≤ mx → Yields F (body (Int32.ofNat j))
      (if j < mx ∧ UInt16.ofNat (c j) = 0 then .next (Int32.ofNat (j + 1)) else .done 0 (Int32.ofNat j)) H) :
    Yields F (Wado.loop (Int32.ofNat J) body) (0, Int32.ofNat (up c mx J)) H := by
  have hz : ∀ j, UInt16.ofNat (c j) = 0 ↔ c j = 0 := fun j => by
    constructor
    · intro h
      have := congrArg UInt16.toNat h
      simpa [UInt16.toNat_ofNat', Nat.mod_eq_of_lt (show c j < 2 ^ 16 from hc j)] using this
    · intro h; rw [h]; rfl
  have : ∀ d j, mx = j + d → J ≤ j → ∀ G, d < G →
      Yields F (loopN body G (Int32.ofNat j)) (0, Int32.ofNat (up c mx j)) H := by
    intro d
    induction d with
    | zero =>
      intro j hj hJj G hG mem hm
      obtain ⟨G, rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
      have := hb j hJj (by omega) mem hm
      simp only [show ¬ j < mx by omega, false_and, ↓reduceIte] at this
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, this]
      rw [up]
      simp only [show ¬ j < mx by omega, false_and, ↓reduceIte]
      rfl
    | succ d ih =>
      intro j hj hJj G hG mem hm
      obtain ⟨G, rfl⟩ : ∃ G', G = G' + 1 := ⟨G - 1, by omega⟩
      have := hb j hJj (by omega) mem hm
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind]
      rw [up]
      by_cases e : c j = 0
      · simp only [(hz _).mpr e, show j < mx by omega, and_self, ↓reduceIte] at this
        rw [this]
        simp only [e, show j < mx by omega, and_self, ↓reduceIte]
        exact ih (j + 1) (by omega) (by omega) G (by omega) mem hm
      · simp only [show ¬ UInt16.ofNat (c j) = 0 from fun h => e ((hz _).mp h), and_false,
          ↓reduceIte] at this
        rw [this]
        simp only [e, and_false, ↓reduceIte]
        rfl
  exact this (mx - J) J (by omega) (Nat.le_refl _) F (by omega)

end TranslatedInflateTablePre
