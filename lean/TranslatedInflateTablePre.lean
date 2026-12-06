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

set_option linter.unusedVariables false in
/-- The loop that counts the lengths ends after the last symbol. -/
theorem count_end_yields (la : Array UInt16) (nl off n F : Nat) (H : Mem → Prop) (cnt : L16) (hn : n < 2 ^ 31) :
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
        return Step.next (count, «sym$14»)) (cnt, Int32.ofNat n))
      (.done 0 (cnt, Int32.ofNat n)) H := by
  simp only [i32_lt n n hn hn, Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
  exact Yields.pure _ _ _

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

/-! ## The check that the lengths form a code -/

/-- The codes of length `k` left unused once the lengths up to `k` take theirs:
negative when they ask for more codes than there are. -/
def lft (c : Nat → Nat) : Nat → Int
  | 0 => 1
  | k + 1 => 2 * lft c k - c (k + 1)

theorem lft_le (c : Nat → Nat) : ∀ k, lft c k ≤ 2 ^ k
  | 0 => by simp [lft]
  | k + 1 => by
    have := lft_le c k
    simp only [lft]; push_cast [Nat.pow_succ]; omega

/-- Where the counts are those of the sorted lengths `l`, all nonzero, `lft`
is what the codes up to each length leave of its slots. -/
theorem lft_kraft (l : Nat → Nat) (m : Nat) (c : Nat → Nat) (h1 : ∀ i, i < m → 1 ≤ l i)
    (hc : ∀ k, 1 ≤ k → c k = rem l m 0 k) : ∀ D, lft c D = 2 ^ D - (kraft l m 0 D : Int)
  | 0 => by
    have := kraft_zero l m 0 m 0 (by omega) (fun j _ hj => by have := h1 j hj; omega)
    simp [lft, this]
  | D + 1 => by
    rw [lft, lft_kraft l m c h1 hc D, kraft_step l m D m 0 (by omega), hc (D + 1) (by omega)]
    push_cast [Nat.pow_succ]
    omega

/-- Lengths the Kraft check accepts give each code room at its length. -/
theorem fits_of_kraft {l : Nat → Nat} {m : Nat} (hm : Mono l m) (c : Nat → Nat) (h1 : ∀ i, i < m → 1 ≤ l i)
    (h15 : ∀ i, i < m → l i ≤ 15) (hc : ∀ k, 1 ≤ k → c k = rem l m 0 k) (hok : ∀ D, D ≤ 15 → 0 ≤ lft c D) :
    ∀ i, i < m → seqCode l i < 2 ^ l i := by
  intro i hi
  have ht := kraft_tele hm (l i) i hi (Nat.le_refl _)
  rw [kraft_succ l m i (l i) hi] at ht
  simp only [Nat.le_refl, ↓reduceIte, Nat.sub_self, Nat.pow_zero, Nat.mul_one] at ht
  have hk := lft_kraft l m c h1 hc (l i)
  have := hok (l i) (h15 i hi)
  have hp : ((2 ^ l i : Nat) : Int) = 2 ^ l i := by push_cast; rfl
  omega

/-- No sorted length is past the last. -/
theorem rem_above {l : Nat → Nat} {m : Nat} (hm : Mono l m) (hpos : 0 < m) (k : Nat) (hk : l (m - 1) < k) :
    rem l m 0 k = 0 := by
  by_cases h : 0 < rem l m 0 k
  · obtain ⟨j, -, hj, hl⟩ := rem_pos l m k m 0 (by omega) h
    have := hm.le (m - 1 - j) j (by omega)
    rw [show j + (m - 1 - j) = m - 1 by omega] at this
    omega
  · omega

/-- Lengths the Kraft check finds complete leave no code after the last. -/
theorem full_of_kraft {l : Nat → Nat} {m : Nat} (hm : Mono l m) (hpos : 0 < m) (c : Nat → Nat)
    (h1 : ∀ i, i < m → 1 ≤ l i) (hc : ∀ k, 1 ≤ k → c k = rem l m 0 k) (hM : l (m - 1) ≤ 15)
    (hzero : lft c 15 = 0) : seqCode l (m - 1) + 1 = 2 ^ l (m - 1) := by
  have up : ∀ j, lft c (l (m - 1) + j) = 2 ^ j * lft c (l (m - 1)) := by
    intro j
    induction j with
    | zero => simp
    | succ j ih =>
      rw [show l (m - 1) + (j + 1) = l (m - 1) + j + 1 by omega, lft, ih,
        hc _ (by omega), rem_above hm hpos _ (by omega)]
      rw [Int.pow_succ]
      simp only [Int.natCast_zero, Int.sub_zero, Int.mul_comm]
      rw [Int.mul_assoc]
  have h15 := up (15 - l (m - 1))
  rw [show l (m - 1) + (15 - l (m - 1)) = 15 by omega, hzero] at h15
  have hp : (0 : Int) < 2 ^ (15 - l (m - 1)) := by
    have := Nat.two_pow_pos (15 - l (m - 1)); exact_mod_cast this
  have hz : lft c (l (m - 1)) = 0 := by
    rcases Int.mul_eq_zero.mp h15.symm with h | h
    · omega
    · exact h
  have hk := lft_kraft l m c h1 hc (l (m - 1))
  have ht := kraft_tele hm (l (m - 1)) (m - 1) (by omega) (Nat.le_refl _)
  rw [kraft_succ l m (m - 1) _ (by omega), kraft_end l m (m - 1 + 1) _ (by omega)] at ht
  simp only [Nat.le_refl, ↓reduceIte, Nat.sub_self, Nat.pow_zero, Nat.mul_one] at ht
  have hp2 : ((2 ^ l (m - 1) : Nat) : Int) = 2 ^ l (m - 1) := by push_cast; rfl
  omega

theorem i32_sub_int (a b : Nat) : Int32.ofNat a - Int32.ofNat b = Int32.ofInt ((a : Int) - b) := by
  rw [Int32.ofInt_sub, Int32.ofInt_eq_ofNat, Int32.ofInt_eq_ofNat]

set_option linter.unusedVariables false in
/-- One pass of the check, at length `j + 1`, with `a` codes left after length `j`. -/
theorem kraft_pass_yields (c : Nat → Nat) (a j F : Nat) (r : Int32 × Int32 × Int32) (H : Mem → Prop)
    (hj : j < 15) (ha : a ≤ 2 ^ 15) (hc : c (j + 1) < 2 ^ 16) :
    Yields F
      ((fun ((left, «clen$20», «$returned») : Int32 × Int32 × (Int32 × Int32 × Int32)) => do
        let mut left := left
        let mut «clen$20» := «clen$20»
        let mut «$returned» := «$returned»
        if (!(decide («clen$20» ≤ (← «core:zlib/MAXBITS»)))) then
          return Step.done 0 (left, «clen$20», «$returned»)
        left := (left <<< (1 : Int32))
        left := (left - (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» (cntList c) «clen$20») : Int32))
        if (decide (left < (0 : Int32))) then
          «$returned» := ((-1 : Int32), (0 : Int32), (0 : Int32))
          return Step.done 1 (left, «clen$20», «$returned»)
        «clen$20» := («clen$20» + (1 : Int32))
        return Step.next (left, «clen$20», «$returned»)) (Int32.ofNat a, Int32.ofNat (j + 1), r))
      (if (2 * a : Int) - c (j + 1) < 0 then
        .done 1 (Int32.ofInt ((2 * a : Int) - c (j + 1)), Int32.ofNat (j + 1), ((-1 : Int32), (0 : Int32), (0 : Int32)))
       else .next (Int32.ofNat (2 * a - c (j + 1)), Int32.ofNat (j + 2), r)) H := by
  simp only [«core:zlib/MAXBITS», pure_bind, i32_lit, i32_le (j + 1) 15 (by omega) (by decide),
    show j + 1 ≤ 15 by omega, decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    i32_shl a 1 (by decide), Nat.pow_one]
  refine Yields.bind (cntList_get c (j + 1) F (by omega) H) ?_
  simp only [cast_u16_i32, UInt16.toNat_ofNat', Nat.mod_eq_of_lt hc, i32_sub_int,
    show ((a * 2 : Nat) : Int) - c (j + 1) = (2 * a : Int) - c (j + 1) by push_cast; omega]
  have hv : (Int32.ofInt ((2 * a : Int) - c (j + 1))).toInt = (2 * a : Int) - c (j + 1) :=
    Int32.toInt_ofInt_of_le (by omega) (by omega)
  by_cases hn : (2 * a : Int) - c (j + 1) < 0
  · simp only [Int32.lt_iff_toInt_lt, hv, show (Int32.ofNat 0).toInt = 0 from rfl, hn, decide_true,
      ↓reduceIte]
    exact Yields.pure _ _ _
  · simp only [Int32.lt_iff_toInt_lt, hv, show (Int32.ofNat 0).toInt = 0 from rfl, hn, decide_false,
      Bool.false_eq_true, ↓reduceIte, i32_add]
    refine Yields.pure_of_eq ?_
    rw [show (2 * a : Int) - c (j + 1) = ((2 * a - c (j + 1) : Nat) : Int) by omega, Int32.ofInt_eq_ofNat]

set_option linter.unusedVariables false in
/-- The check ends past the longest length. -/
theorem kraft_end_yields (c : Nat → Nat) (left : Int32) (F : Nat) (r : Int32 × Int32 × Int32) (H : Mem → Prop) :
    Yields F
      ((fun ((left, «clen$20», «$returned») : Int32 × Int32 × (Int32 × Int32 × Int32)) => do
        let mut left := left
        let mut «clen$20» := «clen$20»
        let mut «$returned» := «$returned»
        if (!(decide («clen$20» ≤ (← «core:zlib/MAXBITS»)))) then
          return Step.done 0 (left, «clen$20», «$returned»)
        left := (left <<< (1 : Int32))
        left := (left - (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» (cntList c) «clen$20») : Int32))
        if (decide (left < (0 : Int32))) then
          «$returned» := ((-1 : Int32), (0 : Int32), (0 : Int32))
          return Step.done 1 (left, «clen$20», «$returned»)
        «clen$20» := («clen$20» + (1 : Int32))
        return Step.next (left, «clen$20», «$returned»)) (left, Int32.ofNat 16, r))
      (.done 0 (left, Int32.ofNat 16, r)) H := by
  simp only [«core:zlib/MAXBITS», pure_bind, i32_lit, i32_le 16 15 (by decide) (by decide),
    show ¬ 16 ≤ 15 by omega, decide_false, Bool.not_false, ↓reduceIte]
  exact Yields.pure _ _ _

/-- The pass at length `j + 1`, given `a` codes left after length `j`, as
`kraft_pass_yields` states it. -/
def KraftPass (c : Nat → Nat) (F : Nat) (r : Int32 × Int32 × Int32) (H : Mem → Prop)
    (body : Int32 × Int32 × (Int32 × Int32 × Int32) → M (Step (Int32 × Int32 × (Int32 × Int32 × Int32)))) :
    Prop :=
  (∀ a j, j < 15 → a ≤ 2 ^ 15 → Yields F (body (Int32.ofNat a, Int32.ofNat (j + 1), r))
    (if (2 * a : Int) - c (j + 1) < 0 then
      .done 1 (Int32.ofInt ((2 * a : Int) - c (j + 1)), Int32.ofNat (j + 1), ((-1 : Int32), (0 : Int32), (0 : Int32)))
     else .next (Int32.ofNat (2 * a - c (j + 1)), Int32.ofNat (j + 2), r)) H) ∧
  ∀ left, Yields F (body (left, Int32.ofNat 16, r)) (.done 0 (left, Int32.ofNat 16, r)) H

/-- The check passes when no length asks for more codes than are left. -/
theorem kraft_loop_ok (c : Nat → Nat) (F : Nat) (r : Int32 × Int32 × Int32) (H : Mem → Prop)
    (body : Int32 × Int32 × (Int32 × Int32 × Int32) → M (Step (Int32 × Int32 × (Int32 × Int32 × Int32))))
    (hF : 15 < F) (hb : KraftPass c F r H body) (hok : ∀ j, j ≤ 15 → 0 ≤ lft c j) :
    Yields F (Wado.loop (Int32.ofNat 1, Int32.ofNat 1, r) body)
      (0, (Int32.ofNat (lft c 15).toNat, Int32.ofNat 16, r)) H := by
  refine loop_leaves _ body (fun j => (Int32.ofNat (lft c j).toNat, Int32.ofNat (j + 1), r)) 15 F 0 _ rfl hF ?_ (hb.2 _)
  intro j hj
  have h1 := hok j (by omega)
  have h2 := hok (j + 1) (by omega)
  have hl := lft_le c j
  have hp : (2 ^ j : Nat) ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) (by omega)
  have hp' : ((2 ^ j : Nat) : Int) = 2 ^ j := by push_cast; rfl
  have := hb.1 (lft c j).toNat j hj (by omega)
  simp only [lft] at h2
  simp only [show ¬ ((2 * ((lft c j).toNat : Int)) - c (j + 1) < 0) by omega, ↓reduceIte] at this
  have e : 2 * (lft c j).toNat - c (j + 1) = (lft c (j + 1)).toNat := by simp only [lft]; omega
  rw [e] at this
  exact this

/-- The check fails at the first length that asks for more codes than are left. -/
theorem kraft_loop_bad (c : Nat → Nat) (F j0 : Nat) (r : Int32 × Int32 × Int32) (H : Mem → Prop)
    (body : Int32 × Int32 × (Int32 × Int32 × Int32) → M (Step (Int32 × Int32 × (Int32 × Int32 × Int32))))
    (hF : 15 < F) (hb : KraftPass c F r H body) (hj0 : 1 ≤ j0) (hj15 : j0 ≤ 15)
    (hok : ∀ j, j < j0 → 0 ≤ lft c j) (hbad : lft c j0 < 0) :
    Yields F (Wado.loop (Int32.ofNat 1, Int32.ofNat 1, r) body)
      (1, (Int32.ofInt (lft c j0), Int32.ofNat j0, ((-1 : Int32), (0 : Int32), (0 : Int32)))) H := by
  obtain ⟨k, rfl⟩ : ∃ k, j0 = k + 1 := ⟨j0 - 1, by omega⟩
  have hpass : ∀ j, j ≤ k → Yields F (body (Int32.ofNat (lft c j).toNat, Int32.ofNat (j + 1), r))
      (if j = k then .done 1 (Int32.ofInt (lft c (k + 1)), Int32.ofNat (k + 1), ((-1 : Int32), (0 : Int32), (0 : Int32)))
       else .next (Int32.ofNat (lft c (j + 1)).toNat, Int32.ofNat (j + 1 + 1), r)) H := by
    intro j hj
    have h1 := hok j (by omega)
    have hl := lft_le c j
    have hp : (2 ^ j : Nat) ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) (by omega)
    have hp' : ((2 ^ j : Nat) : Int) = 2 ^ j := by push_cast; rfl
    have := hb.1 (lft c j).toNat j (by omega) (by omega)
    have e2 : (2 * ((lft c j).toNat : Int)) - c (j + 1) = lft c (j + 1) := by simp only [lft]; omega
    rw [e2] at this
    by_cases hjk : j = k
    · subst hjk
      simp only [hbad, ↓reduceIte] at this
      simpa using this
    · have h2 := hok (j + 1) (by omega)
      simp only [show ¬ lft c (j + 1) < 0 by omega, ↓reduceIte, hjk] at this ⊢
      rw [show 2 * (lft c j).toNat - c (j + 1) = (lft c (j + 1)).toNat by simp only [lft] at h2 ⊢; omega] at this
      exact this
  refine loop_leaves _ body (fun j => (Int32.ofNat (lft c j).toNat, Int32.ofNat (j + 1), r)) k F 1 _ rfl
    (by omega) (fun j hj => ?_) ?_
  · have := hpass j (by omega)
    simp only [show j ≠ k by omega, ↓reduceIte] at this
    exact this
  · have := hpass k (Nat.le_refl _)
    simp only [↓reduceIte] at this
    exact this

/-! ## Where each length's symbols start -/

/-- How many symbols have a length from 1 below `k`: where the symbols of
length `k` start in the sorted list. -/
def offOf (c : Nat → Nat) : Nat → Nat
  | 0 => 0
  | k + 1 => offOf c k + if k = 0 then 0 else c k

/-- The offsets once the loop has set them up to length `j`. -/
def offsAt (c : Nat → Nat) (j : Nat) : Nat → Nat := fun k => if k ≤ j then offOf c k else 0

theorem u16_add (a b : Nat) : UInt16.ofNat a + UInt16.ofNat b = UInt16.ofNat (a + b) :=
  (UInt16.ofNat_add a b).symm

set_option linter.unusedVariables false in
/-- One pass of the loop that sets the offsets, at length `j`. -/
theorem offs_pass_yields (c : Nat → Nat) (j F : Nat) (H : Mem → Prop) (hj1 : 1 ≤ j) (hj : j < 15) :
    Yields F
      ((fun ((offs, «clen$21») : L16 × Int32) => do
        let mut offs := offs
        let mut «clen$21» := «clen$21»
        if (!(decide («clen$21» < (← «core:zlib/MAXBITS»)))) then
          return Step.done 0 (offs, «clen$21»)
        let («$result_14», «$lent_15») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» offs («clen$21» + (1 : Int32)) ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» offs «clen$21») + (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» (cntList c) «clen$21»))
        offs := «$lent_15»
        «clen$21» := («clen$21» + (1 : Int32))
        return Step.next (offs, «clen$21»)) (cntList (offsAt c j), Int32.ofNat j))
      (.next (cntList (offsAt c (j + 1)), Int32.ofNat (j + 1))) H := by
  simp only [«core:zlib/MAXBITS», pure_bind, i32_lit, i32_lt j 15 (by omega) (by decide), hj, decide_true,
    Bool.not_true, Bool.false_eq_true, ↓reduceIte, i32_add]
  refine Yields.bind (cntList_get _ j F (by omega) H) ?_
  refine Yields.bind (cntList_get c j F (by omega) H) ?_
  simp only [u16_add]
  refine Yields.bind (cntList_set _ (j + 1) _ F (by omega) H) ?_
  have e : (fun k => if k = j + 1 then offsAt c j j + c j else offsAt c j k) = offsAt c (j + 1) := by
    funext k
    simp only [offsAt, ↓reduceIte, Nat.le_refl]
    by_cases e : k = j + 1
    · simp [e, offOf, show j ≠ 0 by omega]
    · simp only [e, ↓reduceIte]
      by_cases hk : k ≤ j
      · simp [hk, show k ≤ j + 1 by omega]
      · simp [hk, show ¬ k ≤ j + 1 by omega]
  simp only [e]
  exact Yields.pure _ _ _

set_option linter.unusedVariables false in
/-- The loop that sets the offsets ends at the longest length. -/
theorem offs_end_yields (c : Nat → Nat) (o : L16) (F : Nat) (H : Mem → Prop) :
    Yields F
      ((fun ((offs, «clen$21») : L16 × Int32) => do
        let mut offs := offs
        let mut «clen$21» := «clen$21»
        if (!(decide («clen$21» < (← «core:zlib/MAXBITS»)))) then
          return Step.done 0 (offs, «clen$21»)
        let («$result_14», «$lent_15») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» offs («clen$21» + (1 : Int32)) ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» offs «clen$21») + (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» (cntList c) «clen$21»))
        offs := «$lent_15»
        «clen$21» := («clen$21» + (1 : Int32))
        return Step.next (offs, «clen$21»)) (o, Int32.ofNat 15))
      (.done 0 (o, Int32.ofNat 15)) H := by
  simp only [«core:zlib/MAXBITS», pure_bind, i32_lit, i32_lt 15 15 (by decide) (by decide),
    Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
  exact Yields.pure _ _ _

/-! ## The symbols sorted by length -/

/-- `work` once the sort has placed the first `i` symbols: each symbol of a
nonzero length goes after its length's offset and the earlier symbols of that
length. -/
def workArr (la : Array UInt16) (lo : Nat) (c : Nat → Nat) (wa0 : Array UInt16) : Nat → Array UInt16
  | 0 => wa0
  | i + 1 =>
    if la[lo + i]!.toNat = 0 then workArr la lo c wa0 i
    else (workArr la lo c wa0 i).set! (offOf c la[lo + i]!.toNat + cntOf la lo i la[lo + i]!.toNat) (UInt16.ofNat i)

theorem workArr_size (la : Array UInt16) (lo : Nat) (c : Nat → Nat) (wa0 : Array UInt16) :
    ∀ i, (workArr la lo c wa0 i).size = wa0.size
  | 0 => rfl
  | i + 1 => by
    simp only [workArr]
    split
    · exact workArr_size la lo c wa0 i
    · rw [Array.size_set!]; exact workArr_size la lo c wa0 i

/-- The offsets once the sort has placed the first `i` symbols. -/
def sortOffs (la : Array UInt16) (lo : Nat) (c : Nat → Nat) (i : Nat) : Nat → Nat :=
  fun k => if k ≤ 15 then offOf c k + (if k = 0 then 0 else cntOf la lo i k) else 0

theorem sortOffs_zero (la : Array UInt16) (lo : Nat) (c : Nat → Nat) :
    sortOffs la lo c 0 = offsAt c 15 := by
  funext k
  simp only [sortOffs, offsAt, cntOf, List.range_zero, List.filter_nil, List.length_nil]
  split
  · split
    · subst_vars; rfl
    · rfl
  · rfl

theorem u16_ne_zero (x : UInt16) : (x != 0) = decide (x.toNat ≠ 0) := by
  by_cases h : x = 0
  · subst h; rfl
  · have : x.toNat ≠ 0 := fun e => h (UInt16.toNat_inj.mp (by simpa using e))
    simp [h, this]

set_option linter.unusedVariables false in
/-- One pass of the sort, at symbol `i`. -/
theorem sort_pass_yields (la wa0 : Array UInt16) (nl lo n nw i F : Nat) (c : Nat → Nat) (H : Mem → Prop)
    (hla : la.size = nl) (hnl : nl < 2 ^ 31) (hwa : wa0.size = nw) (hnw : nw < 2 ^ 31)
    (hn : n < 2 ^ 16) (hi : i < n) (hin : lo + i < nl) (hl : la[lo + i]!.toNat < 16)
    (hidx : la[lo + i]!.toNat ≠ 0 →
      offOf c la[lo + i]!.toNat + cntOf la lo i la[lo + i]!.toNat < nw ∧
      offOf c la[lo + i]!.toNat + cntOf la lo i la[lo + i]!.toNat + 1 < 2 ^ 16) :
    Yields F
      ((fun ((work, offs, «sym$22») : L16 × L16 × Int32) => do
        let mut work := work
        let mut offs := offs
        let mut «sym$22» := «sym$22»
        if (!(decide («sym$22» < Int32.ofNat n))) then
          return Step.done 0 (work, offs, «sym$22»)
        let «l$23» : UInt16 := (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» { repr := la, used := Int32.ofNat nl } (Int32.ofNat lo + «sym$22»))
        if («l$23» != (0 : UInt16)) then
          let off : Int32 := (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» offs (Wado.cast «l$23» : Int32)) : Int32)
          let («$result_17», «$lent_18») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» work off (Wado.cast «sym$22» : UInt16)
          work := «$lent_18»
          let «$ca_4» : Int32 := (Wado.cast «l$23» : Int32)
          let («$result_19», «$lent_20») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» offs «$ca_4» ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» offs «$ca_4») + (1 : UInt16))
          offs := «$lent_20»
          pure ()
        «sym$22» := («sym$22» + (1 : Int32))
        return Step.next (work, offs, «sym$22»))
        ({ repr := workArr la lo c wa0 i, used := Int32.ofNat nw }, cntList (sortOffs la lo c i), Int32.ofNat i))
      (.next ({ repr := workArr la lo c wa0 (i + 1), used := Int32.ofNat nw }, cntList (sortOffs la lo c (i + 1)),
        Int32.ofNat (i + 1))) H := by
  simp only [i32_lt i n (by omega) (by omega), hi, decide_true, Bool.not_true, Bool.false_eq_true,
    ↓reduceIte, i32_add]
  refine Yields.bind (get_yields la nl hla hnl (lo + i) F hin H) ?_
  simp only [u16_ne_zero]
  by_cases hz : la[lo + i]!.toNat = 0
  · simp only [hz, ne_eq, not_true_eq_false, decide_false, Bool.false_eq_true, ↓reduceIte,
      i32_lit, i32_add]
    have hw : workArr la lo c wa0 (i + 1) = workArr la lo c wa0 i := by simp only [workArr, hz, ↓reduceIte]
    have ho : sortOffs la lo c (i + 1) = sortOffs la lo c i := by
      funext k
      simp only [sortOffs, cntOf_succ, hz]
      split
      · split
        · rfl
        · simp only [show ¬ (0 = k) by omega, ↓reduceIte, Nat.add_zero]
      · rfl
    rw [hw, ho]
    exact Yields.pure _ _ _
  · obtain ⟨hix, hv⟩ := hidx hz
    simp only [hz, ne_eq, not_false_eq_true, decide_true, ↓reduceIte, cast_u16_i32]
    refine Yields.bind (cntList_get _ _ F hl H) ?_
    simp only [sortOffs, show la[lo + i]!.toNat ≤ 15 by omega, hz, ↓reduceIte,
      UInt16.toNat_ofNat', Nat.mod_eq_of_lt (show offOf c la[lo + i]!.toNat + cntOf la lo i la[lo + i]!.toNat < 2 ^ 16 by omega),
      cast_i32_u16 i (by omega)]
    refine Yields.bind (set_yields (workArr la lo c wa0 i) nw (by rw [workArr_size, hwa]) hnw _ F
      (by omega) _ H) ?_
    refine Yields.bind (cntList_get _ _ F hl H) ?_
    simp only [sortOffs, show la[lo + i]!.toNat ≤ 15 by omega, hz, ↓reduceIte, u16_succ]
    refine Yields.bind (cntList_set _ _ _ F hl H) ?_
    simp only [i32_lit, i32_add]
    have hw : workArr la lo c wa0 (i + 1) = (workArr la lo c wa0 i).set!
        (offOf c la[lo + i]!.toNat + cntOf la lo i la[lo + i]!.toNat) (UInt16.ofNat i) := by
      simp only [workArr, hz, ↓reduceIte]
    have ho : (fun j => if j = la[lo + i]!.toNat then
          offOf c la[lo + i]!.toNat + cntOf la lo i la[lo + i]!.toNat + 1 else sortOffs la lo c i j) =
        sortOffs la lo c (i + 1) := by
      funext k
      simp only [sortOffs, cntOf_succ]
      by_cases e : k = la[lo + i]!.toNat
      · subst e; simp [show la[lo + i]!.toNat ≤ 15 by omega, hz]; omega
      · simp only [e, ↓reduceIte, Ne.symm e, Nat.add_zero]
    rw [hw, ← ho]
    exact Yields.pure _ _ _

set_option linter.unusedVariables false in
/-- The sort ends after the last symbol. -/
theorem sort_end_yields (la : Array UInt16) (nl lo n F : Nat) (H : Mem → Prop) (w o : L16) (hn : n < 2 ^ 31) :
    Yields F
      ((fun ((work, offs, «sym$22») : L16 × L16 × Int32) => do
        let mut work := work
        let mut offs := offs
        let mut «sym$22» := «sym$22»
        if (!(decide («sym$22» < Int32.ofNat n))) then
          return Step.done 0 (work, offs, «sym$22»)
        let «l$23» : UInt16 := (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» { repr := la, used := Int32.ofNat nl } (Int32.ofNat lo + «sym$22»))
        if («l$23» != (0 : UInt16)) then
          let off : Int32 := (Wado.cast (← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» offs (Wado.cast «l$23» : Int32)) : Int32)
          let («$result_17», «$lent_18») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» work off (Wado.cast «sym$22» : UInt16)
          work := «$lent_18»
          let «$ca_4» : Int32 := (Wado.cast «l$23» : Int32)
          let («$result_19», «$lent_20») ← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexAssign<i32>::index_assign» offs «$ca_4» ((← «core:prelude/list.wado/core:prelude/list.wado/List<u16>^core:prelude/traits.wado/IndexValue<i32>::index_value» offs «$ca_4») + (1 : UInt16))
          offs := «$lent_20»
          pure ()
        «sym$22» := («sym$22» + (1 : Int32))
        return Step.next (work, offs, «sym$22»)) (w, o, Int32.ofNat n))
      (.done 0 (w, o, Int32.ofNat n)) H := by
  simp only [i32_lt n n hn hn, Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
  exact Yields.pure _ _ _

end TranslatedInflateTablePre
