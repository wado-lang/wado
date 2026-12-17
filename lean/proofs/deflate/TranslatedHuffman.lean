import TranslatedMatcher

/-!
# `build_huffman_tree`'s pieces, as `wado lean` translates them
-/

open Wado Translated TranslatedStep TranslatedMatcher

namespace TranslatedHuffman

/-! ## Lists of `[rank, frequency, symbol]` -/

abbrev Row := Int32 × Int32 × Int32
abbrev Rows := «core:prelude/list.wado/List<[i32,i32,i32]>»

/-- `l` holds `vs`. -/
structure RowsHold (l : Rows) (vs : List Row) : Prop where
  used : l.used = Int32.ofNat vs.length
  size : vs.length ≤ l.repr.size
  small : vs.length < 2 ^ 30
  get : ∀ k, (hk : k < vs.length) → l.repr[k]? = some (some vs[k])

theorem rows_len (l : Rows) (vs : List Row) (h : RowsHold l vs) :
    «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>::len» l = pure (Int32.ofNat vs.length) := by
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>::len», h.used]

theorem rows_get (l : Rows) (vs : List Row) (h : RowsHold l vs) (k : Nat) (hk : k < vs.length) :
    «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      l (Int32.ofNat k) = pure vs[k] := by
  have hs := h.small
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    rows_len l vs h, Builtin.array_get_value, Int32.toInt_ofNat_of_lt (show k < 2 ^ 31 by omega), Int.toNat_natCast,
    h.get k hk, i32_lit, i32_le 0 k (by omega) (by omega), i32_lt k vs.length (by omega) (by omega), Nat.zero_le, hk,
    decide_true, Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind,
    i32_lt k 0 (by omega) (by omega), Nat.not_lt_zero]
  rfl

theorem rows_set (l : Rows) (vs : List Row) (h : RowsHold l vs) (k : Nat) (hk : k < vs.length) (v : Row) :
    «core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»
      l (Int32.ofNat k) v = pure ((), { l with repr := l.repr.set! k (some v) }) ∧
    RowsHold { l with repr := l.repr.set! k (some v) } (vs.set k v) := by
  have hs := h.small
  have hsz := h.size
  constructor
  · simp only [«core:prelude/list.wado/core:prelude/list.wado/List<[i32,i32,i32]>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
      «core:prelude/array.wado/Array<[i32,i32,i32]>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
      Builtin.array_set, h.used, Int32.toInt_ofNat_of_lt (show k < 2 ^ 31 by omega), Int.toNat_natCast, i32_lit,
      i32_le 0 k (by omega) (by omega), i32_lt k vs.length (by omega) (by omega), Nat.zero_le, hk, decide_true,
      Bool.and_self, Bool.not_true, Bool.false_eq_true, ↓reduceIte, show k < l.repr.size by omega, and_self]
    rfl
  · refine ⟨by simp [h.used], by simp; omega, by simp; omega, fun j hj => ?_⟩
    simp only [List.length_set] at hj
    simp only [Array.set!_eq_setIfInBounds, Array.getElem?_setIfInBounds, List.getElem_set]
    by_cases e : k = j
    · subst e; simp [show k < l.repr.size by omega]
    · simp only [e, ↓reduceIte]; exact h.get j hj

/-! ## `sort_ranked` -/

/-- One shift of the insertion: the hole moves down a place. -/
theorem shift_perm (L : List Row) (key : Row) (j : Nat) (h1 : 1 ≤ j) (hj : j < L.length) :
    ((L.set j L[j - 1]).set (j - 1) key).Perm (L.set j key) := by
  rw [List.perm_iff_count]
  intro b
  rw [List.count_set (by simp; omega), List.count_set hj, List.count_set hj]
  simp only [List.getElem_set, show j ≠ j - 1 by omega, ↓reduceIte]
  have hpos : (L[j] == b) = true → 1 ≤ List.count b L := fun e =>
    List.count_pos_iff.mpr (by rw [beq_iff_eq] at e; subst e; exact List.getElem_mem hj)
  split <;> split <;> split <;> omega

theorem sort_ranked_ok (l : Rows) (vs : List Row) (h : RowsHold l vs) (F : Nat) (hF : vs.length < F)
    (H : Mem → Prop) :
    ∃ l' ws, RowsHold l' ws ∧ ws.Perm vs ∧ Yields F («core:zlib/sort_ranked» l) ((), l') H := by
  simp only [«core:zlib/sort_ranked», «core:zlib/sort_ranked$loop_1».eq_unfold, «core:zlib/sort_ranked$loop_2».eq_unfold]
  let I : Rows × Int32 → Prop := fun s => ∃ i L, s.2 = Int32.ofNat i ∧ 1 ≤ i ∧ i ≤ vs.length + 1 ∧
    RowsHold s.1 L ∧ L.Perm vs
  let μ : Rows × Int32 → Nat := fun s => vs.length + 1 - s.2.toBitVec.toNat
  let Q : Nat × (Rows × Int32) → Prop := fun r => ∃ L, RowsHold r.2.1 L ∧ L.Perm vs
  suffices hs : ∃ b, (∃ l' ws, b = ((), l') ∧ RowsHold l' ws ∧ ws.Perm vs) ∧ Yields F _ b H by
    obtain ⟨_, ⟨l', ws, rfl, hw, hp⟩, hy⟩ := hs
    exact ⟨l', ws, hw, hp, hy⟩
  refine loop_bind_measure _ _ _ I μ Q F ?_ ⟨1, vs, rfl, Nat.le_refl _, by omega, h, List.Perm.refl _⟩
    (by show vs.length + 1 - (Int32.ofNat 1).toBitVec.toNat < F; rw [toNat_ofNat 1 (by omega)]; omega) _ ?_
  · rintro ⟨list, i'⟩ ⟨i, L, hi', h1, hin, hL, hp⟩
    simp only at hi'; subst hi'
    have hn := hL.small
    have hlen := hp.length_eq
    by_cases hi : i < vs.length
    · simp only [rows_len list L hL, hlen, i32_lt i vs.length (by omega) (by omega), hi, decide_true,
        Bool.not_true, Bool.false_eq_true, ↓reduceIte, rows_get list L hL i (by omega), pure_bind, bind_assoc]
      let J : Rows × Int32 → Prop := fun s => ∃ j L', s.2 = Int32.ofNat j ∧ j ≤ i ∧ RowsHold s.1 L' ∧
        L'.length = vs.length ∧ (L'.set j L[i]).Perm vs
      let ν : Rows × Int32 → Nat := fun s => s.2.toBitVec.toNat
      refine loop_bind_measure _ _ _ J ν (fun r => J r.2) F ?_ ⟨i, L, rfl, Nat.le_refl _, hL, hlen, by
          rw [List.set_getElem_self]; exact hp⟩
        (by show (Int32.ofNat i).toBitVec.toNat < F; rw [toNat_ofNat i (by omega)]; omega) _ ?_
      · rintro ⟨list', j'⟩ ⟨j, L', hj', hji, hL', hlen', hp'⟩
        simp only at hj'; subst hj'
        by_cases hj0 : j = 0
        · subst hj0
          refine ⟨.done 0 (list', Int32.ofNat 0), Or.inr ⟨0, _, rfl, 0, L', rfl, hji, hL', hlen', hp'⟩, ?_⟩
          simp only [i32_lit, gt_iff_lt, i32_lt 0 0 (by omega) (by omega), Nat.lt_irrefl, decide_false,
            Bool.false_eq_true, ↓reduceIte, Bool.not_false]
          exact Yields.pure _ _ _
        · have hs1 : Int32.ofNat j - Int32.ofNat 1 = Int32.ofNat (j - 1) := i32_sub j 1 (by omega)
          obtain ⟨c, hc⟩ : ∃ c, «core:zlib/ranks_after» L'[j - 1] L[i] = pure c := ⟨_, rfl⟩
          have hlt : 0 < j := by omega
          cases c
          · refine ⟨.done 0 (list', Int32.ofNat j), Or.inr ⟨0, _, rfl, j, L', rfl, hji, hL', hlen', hp'⟩, ?_⟩
            simp only [i32_lit, gt_iff_lt, i32_lt 0 j (by omega) (by omega), hlt, decide_true, ↓reduceIte,
              hs1, rows_get list' L' hL' (j - 1) (by omega), pure_bind, hc, Bool.not_false]
            exact Yields.pure _ _ _
          · obtain ⟨e, hL''⟩ := rows_set list' L' hL' j (by omega) L'[j - 1]
            refine ⟨.next (_, Int32.ofNat (j - 1)), Or.inl ⟨_, rfl, ⟨j - 1, L'.set j L'[j - 1], rfl, by omega, hL'',
              by simp [hlen'], (shift_perm L' L[i] j (by omega) (by omega)).trans hp'⟩, ?_⟩, ?_⟩
            · simp only [ν]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
            · simp only [i32_lit, gt_iff_lt, i32_lt 0 j (by omega) (by omega), hlt, decide_true, ↓reduceIte,
                hs1, rows_get list' L' hL' (j - 1) (by omega), pure_bind, hc, Bool.not_true, Bool.false_eq_true, e]
              exact Yields.pure _ _ _
      · rintro ⟨e, list', j'⟩ ⟨j, L', hj', hji, hL', hlen', hp'⟩
        simp only at hj'; subst hj'
        obtain ⟨e, hL''⟩ := rows_set list' L' hL' j (by omega) L[i]
        refine ⟨.next (_, Int32.ofNat (i + 1)), Or.inl ⟨_, rfl, ⟨i + 1, L'.set j L[i], rfl, by omega, by omega,
          hL'', hp'⟩, ?_⟩, ?_⟩
        · simp only [μ]; rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]; omega
        · simp only [e, pure_bind, i32_lit, i32_add]
          exact Yields.pure _ _ _
    · refine ⟨.done 0 (list, Int32.ofNat i), Or.inr ⟨0, _, rfl, L, hL, hp⟩, ?_⟩
      simp only [rows_len list L hL, hlen, i32_lt i vs.length (by omega) (by omega), hi, decide_false,
        Bool.not_false, ↓reduceIte, pure_bind]
      exact Yields.pure _ _ _
  · rintro ⟨e, l', i'⟩ ⟨L, hL, hp⟩
    exact ⟨_, ⟨l', L, rfl, hL, hp⟩, Yields.pure _ _ _⟩

/-- info: 'TranslatedHuffman.sort_ranked_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms sort_ranked_ok

end TranslatedHuffman
