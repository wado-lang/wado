import TranslatedAllocator

/-!
# The allocator's records, from one heap to the next

Each step the translated allocator takes, told by the words it writes, keeps
`Core`: unlinking a free block, carving it, pushing a free block, and
appending one at the frontier.
-/

namespace TranslatedAllocator

open Wado Translated

/-- The words `fl_unlink_ok` writes, unlinking the `i`th block of bin `k`. -/
def eraseW (W : Nat → Nat) (k : Nat) (l : List Nat) (i : Nat) : Nat → Nat :=
  let next := nth l (i + 1)
  let prev := if i = 0 then 0 else nth l (i - 1)
  let W1 := if prev = 0 then upd W (slot k) next else upd W (prev + 8) next
  if next = 0 then W1 else upd W1 (next + 12) prev

theorem eraseW_other (W : Nat → Nat) (k : Nat) (l : List Nat) (i x : Nat) (hs : x ≠ slot k)
    (hp : i ≠ 0 → x ≠ nth l (i - 1) + 8) (hn : nth l (i + 1) ≠ 0 → x ≠ nth l (i + 1) + 12)
    (h0 : i ≠ 0 → nth l (i - 1) ≠ 0) : eraseW W k l i x = W x := by
  simp only [eraseW]
  by_cases hi : i = 0
  · subst hi
    by_cases hx : nth l (0 + 1) = 0
    · simp only [hx, ↓reduceIte, upd, hs]
    · simp only [hx, ↓reduceIte, upd, hs, hn hx]
  · by_cases hx : nth l (i + 1) = 0
    · simp only [hi, hx, h0 hi, ↓reduceIte, upd, hp hi]
    · simp only [hi, hx, h0 hi, ↓reduceIte, upd, hp hi, hn hx]

/-- Two words inside blocks of a tiling are one only in one block. -/
theorem Core.own {bs : List Blk} {bins : Nat → List Nat} {fr x : Nat} {W : Nat → Nat} (h : Core bs bins fr x W)
    {B C : Blk} (hB : B ∈ bs) (hC : C ∈ bs) {o o' : Nat} (ho : o < B.size) (ho' : o' < C.size)
    (e : B.addr + o = C.addr + o') : B = C := by
  rcases h.tiles.apart hB hC with h | h | h
  · exact h
  · omega
  · omega

/-- A member of a bin is the header of a free block in it. -/
theorem Core.member {bs : List Blk} {bins : Nat → List Nat} {fr x : Nat} {W : Nat → Nat} (h : Core bs bins fr x W)
    {k i : Nat} (hi : i < (bins k).length) :
    ∃ B ∈ bs, B.addr = nth (bins k) i ∧ B.used = false ∧ flBin B.size = k :=
  h.binned k _ (nth_mem hi)

/-- Unlinking the `i`th block of bin `j` keeps the records, all but that the
block, still free, is in no bin. -/
theorem Core.unlink {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {W : Nat → Nat} (h : Core bs bins fr 0 W)
    (j i : Nat) (hj : j < 33) (hi : i < (bins j).length) :
    Core bs (fun k => if k = j then (bins j).eraseIdx i else bins k) fr (nth (bins j) i)
      (eraseW W j (bins j) i) := by
  have hsp := h.spread j
  have hn' : nth (bins j) (i + 1) ≠ 0 → i + 1 < (bins j).length := fun hn =>
    Decidable.byContradiction fun hl => hn (nth_ge (by omega))
  -- The written words are the bin's head and links of blocks of bin `j`.
  have hw : ∀ y, y ≠ slot j → (y < 152 ∨ ∃ C ∈ bs, ∃ o, o < C.size ∧ y = C.addr + o ∧
      ((∀ p, p < (bins j).length → C.addr ≠ nth (bins j) p) ∨ (o ≠ 8 ∧ o ≠ 12))) →
      eraseW W j (bins j) i y = W y := by
    intro y hys hy
    have hm : ∀ p, p < (bins j).length → ∀ o, o = 8 ∨ o = 12 → y ≠ nth (bins j) p + o := by
      intro p hp o ho e
      obtain ⟨B, hB, hBa, -, -⟩ := h.member hp
      have := h.align hB
      rcases hy with hy | ⟨C, hC, o', ho', hy, hc⟩
      · have := hsp.1 p hp; omega
      · have := h.own hB hC (o := o) (o' := o') (by omega) ho' (by omega)
        subst this
        rcases hc with hc | hc
        · exact hc p hp hBa
        · omega
    exact eraseW_other _ _ _ _ _ hys (fun hi0 => hm (i - 1) (by omega) 8 (.inl rfl))
      (fun hn => hm (i + 1) (hn' hn) 12 (.inr rfl)) (fun hi0 => by have := hsp.1 (i - 1) (by omega); omega)
  have hsl : ∀ k, k < 33 → slot k < 152 := fun k hk => by simp only [slot]; omega
  refine ⟨h.tiles, h.hfr32, fun b hb => ?_, fun k hk => ?_, fun k hk => ?_, fun k => ?_, fun k a ha => ?_,
    fun b hb hu hx => ?_⟩
  · have := h.align hb
    rw [hw b.addr (by have := hsl j hj; omega) (.inr ⟨b, hb, 0, by omega, by omega, .inr (by omega)⟩),
      hw (b.addr + b.size - 8) (by have := hsl j hj; omega)
        (.inr ⟨b, hb, b.size - 8, by omega, by omega, .inr (by omega)⟩)]
    exact h.tags b hb
  · by_cases hkj : k = j
    · subst hkj
      simp only [↓reduceIte]
      exact (h.linked k hk).erase hsp (by omega) i hi
    · simp only [hkj, ↓reduceIte]
      refine (h.linked k hk).frame (hw _ (by simp only [slot]; omega) (.inl (hsl k hk))) fun p hp => ?_
      obtain ⟨C, hC, hCa, -, hCk⟩ := h.member hp
      have := h.align hC
      have notj : ∀ q, q < (bins j).length → C.addr ≠ nth (bins j) q := fun q hq e => by
        obtain ⟨D, hD, hDa, -, hDk⟩ := h.member hq
        have := h.own hC hD (o := 0) (o' := 0) (by omega) (by have := h.align hD; omega) (by omega)
        subst this
        exact hkj (hCk.symm.trans hDk)
      have := hsl j hj
      refine ⟨hw _ (by omega) (.inr ⟨C, hC, 8, by omega, by omega, .inl notj⟩),
        hw _ (by omega) (.inr ⟨C, hC, 12, by omega, by omega, .inl notj⟩)⟩
  · simp only [show k ≠ j by omega, ↓reduceIte]
    exact h.nobin k hk
  · by_cases hkj : k = j
    · subst hkj; simp only [↓reduceIte]; exact (h.nodup k).eraseIdx i
    · simp only [hkj, ↓reduceIte]; exact h.nodup k
  · by_cases hkj : k = j
    · subst hkj
      simp only [↓reduceIte] at ha
      exact h.binned k a (List.mem_of_mem_eraseIdx ha)
    · simp only [hkj, ↓reduceIte] at ha
      exact h.binned k a ha
  · have hm := h.free b hb hu (by have := h.align hb; omega)
    by_cases hkj : flBin b.size = j
    · simp only [hkj, ↓reduceIte]
      rw [hkj] at hm
      obtain ⟨p, hp, hpe⟩ := List.getElem_of_mem hm
      refine List.mem_eraseIdx_iff_getElem.mpr ⟨p, hp, fun e => hx ?_, hpe⟩
      subst e
      rw [nth_lt hi, hpe]
    · simp only [hkj, ↓reduceIte]
      exact hm

end TranslatedAllocator
