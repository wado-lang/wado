import TranslatedAllocator

/-!
# The allocator's records, from one heap to the next

Each step the translated allocator takes, told by the words it writes, keeps
`Core`: unlinking a free block, carving it, pushing a free block, and
appending one at the frontier.
-/

namespace TranslatedAllocator

open Wado Translated

variable {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {xs : List Nat} {W : Nat → Nat}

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
theorem Core.own (h : Core bs bins fr xs W) {B C : Blk} (hB : B ∈ bs) (hC : C ∈ bs) {o o' : Nat} (ho : o < B.size) (ho' : o' < C.size)
    (e : B.addr + o = C.addr + o') : B = C := by
  rcases h.tiles.apart hB hC with h | h | h
  · exact h
  · omega
  · omega

/-- A member of a bin is the header of a free block in it. -/
theorem Core.member (h : Core bs bins fr xs W) {k i : Nat} (hi : i < (bins k).length) :
    ∃ B ∈ bs, B.addr = nth (bins k) i ∧ B.used = false ∧ flBin B.size = k :=
  h.binned k _ (nth_mem hi)

/-- Unlinking the `i`th block of bin `j` keeps the records, all but that the
block, still free, is in no bin. -/
theorem Core.unlink (h : Core bs bins fr xs W) (j i : Nat) (hj : j < 33) (hi : i < (bins j).length) :
    Core bs (fun k => if k = j then (bins j).eraseIdx i else bins k) fr (nth (bins j) i :: xs)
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
  · have hx' : b.addr ≠ nth (bins j) i ∧ b.addr ∉ xs := by simpa using hx
    have hm := h.free b hb hu hx'.2
    by_cases hkj : flBin b.size = j
    · simp only [hkj, ↓reduceIte]
      rw [hkj] at hm
      obtain ⟨p, hp, hpe⟩ := List.getElem_of_mem hm
      refine List.mem_eraseIdx_iff_getElem.mpr ⟨p, hp, fun e => hx'.1 ?_, hpe⟩
      subst e
      rw [nth_lt hi, hpe]
    · simp only [hkj, ↓reduceIte]
      exact hm

theorem Tiles.end_eq : ∀ {l : List Blk} {a e e' : Nat}, Tiles l a e → Tiles l a e' → e = e'
  | [], _, _, _, h, h' => h.symm.trans h'
  | _ :: _, _, _, _, ⟨_, _, _, h⟩, ⟨_, _, _, h'⟩ => Tiles.end_eq h h'

/-- A run of blocks of a tiling, with the blocks before it and after it. -/
theorem Tiles.seg {pre mid post : List Blk} {a e fr : Nat} (h : Tiles (pre ++ mid ++ post) 152 fr)
    (hmid : Tiles mid a e) (hne : mid ≠ []) : Tiles pre 152 a ∧ Tiles post e fr := by
  rw [List.append_assoc] at h
  obtain ⟨m1, h1, h2⟩ := Tiles.append.mp h
  obtain ⟨m2, h3, h4⟩ := Tiles.append.mp h2
  obtain ⟨c, cs, rfl⟩ := List.exists_cons_of_ne_nil hne
  have : m1 = a := h3.1.symm.trans hmid.1
  subst this
  rw [Tiles.end_eq h3 hmid] at h4
  exact ⟨h1, h4⟩

/-- Rewriting a run `mid` of blocks, none of them in a bin, as the blocks
`Ns` over the same bytes keeps the records, given the words `Ns`'s tags. The
free blocks of `Ns` are left out of the bins, at `xs'`. -/
theorem Core.replace (h : Core bs bins fr xs W) {pre mid post Ns : List Blk} {a e : Nat}
    (hbs : bs = pre ++ mid ++ post) (hmid : Tiles mid a e) (hne : mid ≠ [])
    (hin : ∀ m ∈ mid, ∀ k, m.addr ∉ bins k) (hxs : ∀ z ∈ xs, a ≤ z ∧ z < e)
    (hNs : Tiles Ns a e) (W' : Nat → Nat) (hout : ∀ y, y % 4 = 0 → y + 4 ≤ a ∨ e ≤ y → W' y = W y)
    (htag : ∀ n ∈ Ns, W' n.addr = n.tag ∧ W' (n.addr + n.size - 8) = n.tag)
    (xs' : List Nat) (hfree : ∀ n ∈ Ns, n.used = false → n.addr ∈ xs') :
    Core (pre ++ Ns ++ post) bins fr xs' W' := by
  subst hbs
  obtain ⟨hpre, hpost⟩ := Tiles.seg h.tiles hmid hne
  obtain ⟨c, cs, rfl⟩ := List.exists_cons_of_ne_nil hne
  have ha : 152 ≤ a := by
    have := h.align (b := c) (by simp); have := hmid.1; omega
  have other : ∀ b, b ∈ pre ∨ b ∈ post → b.addr + b.size ≤ a ∨ e ≤ b.addr := fun b hb => by
    rcases hb with hb | hb
    · exact .inl (hpre.bounds b hb).2.1
    · exact .inr (hpost.bounds b hb).1
  have mem' : ∀ b, b ∈ pre ∨ b ∈ post → b ∈ pre ++ (c :: cs) ++ post := fun b hb => by
    rcases hb with hb | hb <;> simp [hb]
  -- A block in a bin is outside `mid`.
  have notmid : ∀ C ∈ pre ++ (c :: cs) ++ post, ∀ k, C.addr ∈ bins k → C ∈ pre ∨ C ∈ post := fun C hC k hk => by
    rcases List.mem_append.mp hC with hC | hC
    · rcases List.mem_append.mp hC with hC | hC
      · exact .inl hC
      · exact absurd hk (hin C hC k)
    · exact .inr hC
  refine ⟨?_, h.hfr32, fun b hb => ?_, fun k hk => ?_, h.nobin, h.nodup, fun k a' ha' => ?_,
    fun b hb hu hx => ?_⟩
  · rw [List.append_assoc]
    exact Tiles.append.mpr ⟨a, hpre, Tiles.append.mpr ⟨e, hNs, hpost⟩⟩
  · rcases List.mem_append.mp hb with hb | hb
    · rcases List.mem_append.mp hb with hb | hb
      · have := h.align (mem' b (.inl hb))
        have := other b (.inl hb)
        rw [hout _ (by omega) (by omega), hout _ (by omega) (by omega)]
        exact h.tags b (mem' b (.inl hb))
      · exact htag b hb
    · have := h.align (mem' b (.inr hb))
      have := other b (.inr hb)
      rw [hout _ (by omega) (by omega), hout _ (by omega) (by omega)]
      exact h.tags b (mem' b (.inr hb))
  · refine (h.linked k hk).frame (hout _ (by simp only [slot]; omega) (by simp only [slot]; omega))
      fun p hp => ?_
    obtain ⟨C, hC, hCa, -, -⟩ := h.member hp
    have := h.align hC
    have := other C (notmid C hC k (hCa ▸ nth_mem hp))
    rw [← hCa]
    exact ⟨hout _ (by omega) (by omega), hout _ (by omega) (by omega)⟩
  · obtain ⟨C, hC, hCa, hCu, hCk⟩ := h.binned k a' ha'
    refine ⟨C, ?_, hCa, hCu, hCk⟩
    rcases notmid C hC k (hCa ▸ ha') with hC | hC <;> simp [hC]
  · rcases List.mem_append.mp hb with hb | hb
    · rcases List.mem_append.mp hb with hb | hb
      · have := other b (.inl hb)
        have := h.align (mem' b (.inl hb))
        exact h.free b (mem' b (.inl hb)) hu fun hz => by have := hxs _ hz; omega
      · exact absurd (hfree b hb hu) hx
    · have := other b (.inr hb)
      have := h.align (mem' b (.inr hb))
      exact h.free b (mem' b (.inr hb)) hu fun hz => by have := hxs _ hz; omega

/-- The words `fl_push_ok` writes, pushing `b` onto bin `k`. -/
def pushW (W : Nat → Nat) (k b : Nat) : Nat → Nat :=
  let head := W (slot k)
  let W2 := upd (upd W (b + 8) head) (b + 12) 0
  upd (if head = 0 then W2 else upd W2 (head + 12) b) (slot k) b

theorem pushW_other (W : Nat → Nat) (k b v : Nat) (h8 : v ≠ b + 8) (h12 : v ≠ b + 12)
    (hh : W (slot k) ≠ 0 → v ≠ W (slot k) + 12) (hs : v ≠ slot k) : pushW W k b v = W v := by
  simp only [pushW]
  by_cases h0 : W (slot k) = 0
  · simp only [h0, ↓reduceIte, upd, hs, h12, h8]
  · simp only [h0, ↓reduceIte, upd, hs, hh h0, h12, h8]

/-- Pushing the free block at `y`, in no bin, onto its bin keeps the records,
with nothing left out. -/
theorem Core.push {y : Nat} (h : Core bs bins fr [y] W) (hy : ∀ k, y ∉ bins k) {C : Blk} (hC : C ∈ bs)
    (hCy : C.addr = y) (hCu : C.used = false) :
    Core bs (fun k => if k = flBin C.size then y :: bins k else bins k) fr [] (pushW W (flBin C.size) y) := by
  have hal := h.align hC
  have hk : flBin C.size ≤ 32 := Nat.min_le_right _ _
  have hsl : ∀ k, k < 33 → slot k < 152 := fun k hk => by simp only [slot]; omega
  -- The bin's head is a block other than `C`.
  have hhead : W (slot (flBin C.size)) ≠ 0 → ∃ H ∈ bs, H.addr = W (slot (flBin C.size)) ∧ H ≠ C ∧
      flBin H.size = flBin C.size := fun hn => by
    have hl := (h.linked (flBin C.size) (by omega)).1
    have h0 : 0 < (bins (flBin C.size)).length :=
      Decidable.byContradiction fun h0 => hn (hl.trans (nth_ge (by omega)))
    obtain ⟨H, hH, hHa, -, hHk⟩ := h.member h0
    refine ⟨H, hH, hHa.trans hl.symm, fun e => ?_, hHk⟩
    subst e
    exact hy _ (by rw [← hCy, hHa]; exact nth_mem h0)
  -- A word of a block other than `C` and the head, or a tag, or a word below the heap.
  have hw : ∀ v, v ≠ slot (flBin C.size) → (v < 152 ∨ ∃ D ∈ bs, ∃ o, o < D.size ∧ v = D.addr + o ∧
      ((D ≠ C ∧ (W (slot (flBin C.size)) ≠ 0 → D.addr ≠ W (slot (flBin C.size)))) ∨ (o ≠ 8 ∧ o ≠ 12))) →
      pushW W (flBin C.size) y v = W v := by
    intro v hvs hv
    refine pushW_other _ _ _ _ ?_ ?_ ?_ hvs
    · rcases hv with hv | ⟨D, hD, o, ho, rfl, hc⟩
      · omega
      · intro e
        have := h.own hD hC (o' := 8) ho (by omega) (by omega)
        subst this
        rcases hc with ⟨hc, -⟩ | hc
        · exact hc rfl
        · omega
    · rcases hv with hv | ⟨D, hD, o, ho, rfl, hc⟩
      · omega
      · intro e
        have := h.own hD hC (o' := 12) ho (by omega) (by omega)
        subst this
        rcases hc with ⟨hc, -⟩ | hc
        · exact hc rfl
        · omega
    · intro hn e
      obtain ⟨H, hH, hHa, -, -⟩ := hhead hn
      have := h.align hH
      rcases hv with hv | ⟨D, hD, o, ho, rfl, hc⟩
      · omega
      · have := h.own hD hH (o' := 12) ho (by omega) (by omega)
        subst this
        rcases hc with ⟨-, hc⟩ | hc
        · exact hc hn hHa
        · omega
  refine ⟨h.tiles, h.hfr32, fun b hb => ?_, fun k hk => ?_, fun k hk => ?_, fun k => ?_, fun k a ha => ?_,
    fun b hb hu _ => ?_⟩
  · have := h.align hb
    have := hsl _ (show flBin C.size < 33 by omega)
    rw [hw b.addr (by omega) (.inr ⟨b, hb, 0, by omega, by omega, .inr (by omega)⟩),
      hw (b.addr + b.size - 8) (by omega) (.inr ⟨b, hb, b.size - 8, by omega, by omega, .inr (by omega)⟩)]
    exact h.tags b hb
  · by_cases hkC : k = flBin C.size
    · subst hkC
      simp only [↓reduceIte]
      have hsp := h.spread (flBin C.size)
      refine (h.linked _ hk).push ⟨fun i hi => ?_, fun i j hi hj hij => ?_⟩ (by omega)
      · rcases i with _ | i
        · rw [nth_cons_zero]; omega
        · rw [nth_cons_succ]; exact hsp.1 i (by simp at hi; omega)
      · -- `y` lies apart from every block of the bin, and they from each other
        have apart : ∀ p, p < (bins (flBin C.size)).length →
            y + 16 ≤ nth (bins (flBin C.size)) p ∨ nth (bins (flBin C.size)) p + 16 ≤ y := fun p hp => by
          obtain ⟨D, hD, hDa, -, -⟩ := h.member hp
          have := h.align hD
          rcases h.tiles.apart hC hD with e | e | e
          · subst e; exact absurd (hCy ▸ hDa ▸ nth_mem hp) (hy _)
          · omega
          · omega
        simp only [List.length_cons] at hi hj
        rcases i with _ | i <;> rcases j with _ | j
        · exact absurd rfl hij
        · rw [nth_cons_zero, nth_cons_succ]; have := apart j (by omega); omega
        · rw [nth_cons_zero, nth_cons_succ]; have := apart i (by omega); omega
        · rw [nth_cons_succ, nth_cons_succ]; exact hsp.2 i j (by omega) (by omega) (by omega)
    · simp only [hkC, ↓reduceIte]
      have := hsl k hk
      have := hsl _ (show flBin C.size < 33 by omega)
      refine (h.linked k hk).frame (hw _ (by simp only [slot]; omega) (.inl (hsl k hk))) fun p hp => ?_
      obtain ⟨D, hD, hDa, -, hDk⟩ := h.member hp
      have := h.align hD
      have hDC : D ≠ C ∧ (W (slot (flBin C.size)) ≠ 0 → D.addr ≠ W (slot (flBin C.size))) := by
        refine ⟨fun e => ?_, fun hn e => ?_⟩
        · subst e; exact hy k (hCy ▸ hDa ▸ nth_mem hp)
        · obtain ⟨H, hH, hHa, -, hHk⟩ := hhead hn
          have := h.tiles.inj D hD H hH (e.trans hHa.symm)
          subst this
          exact hkC (hDk.symm.trans hHk)
      rw [← hDa]
      exact ⟨hw _ (by omega) (.inr ⟨D, hD, 8, by omega, rfl, .inl hDC⟩),
        hw _ (by omega) (.inr ⟨D, hD, 12, by omega, rfl, .inl hDC⟩)⟩
  · simp only [show k ≠ flBin C.size by omega, ↓reduceIte]
    exact h.nobin k hk
  · by_cases hkC : k = flBin C.size
    · subst hkC
      simp only [↓reduceIte]
      exact List.nodup_cons.mpr ⟨hy _, h.nodup _⟩
    · simp only [hkC, ↓reduceIte]
      exact h.nodup k
  · by_cases hkC : k = flBin C.size
    · subst hkC
      simp only [↓reduceIte, List.mem_cons] at ha
      rcases ha with rfl | ha
      · exact ⟨C, hC, hCy, hCu, rfl⟩
      · exact h.binned _ a ha
    · simp only [hkC, ↓reduceIte] at ha
      exact h.binned k a ha
  · by_cases hby : b.addr = y
    · have := h.tiles.inj b hb C hC (hby.trans hCy.symm)
      subst this
      simp only [↓reduceIte, List.mem_cons, hby, true_or]
    · have hm := h.free b hb hu (by simpa using hby)
      by_cases hkC : flBin b.size = flBin C.size
      · simp only [hkC, ↓reduceIte, List.mem_cons]
        exact .inr (hkC ▸ hm)
      · simp only [hkC, ↓reduceIte]
        exact hm

/-- The frontier lies where a block's header would. -/
theorem Core.fr_mod (h : Core bs bins fr xs W) : fr % 16 = 8 := by
  have := h.tiles
  clear h
  suffices ∀ (l : List Blk) a, a % 16 = 8 → Tiles l a fr → fr % 16 = 8 from this bs 152 rfl ‹_›
  intro l
  induction l with
  | nil => intro a ha ht; exact ht ▸ ha
  | cons b l ih => intro a ha ⟨_, _, h3, ht⟩; exact ih _ (by omega) ht

/-- A block in use taken at the frontier keeps the records. -/
theorem Core.bump (h : Core bs bins fr xs W) (s r : Nat) (hs16 : s % 16 = 0) (hs32 : 32 ≤ s)
    (h32 : fr + s < 2 ^ 32) :
    Core (bs ++ [⟨fr, s, true, r⟩]) bins (fr + s) xs (upd (upd W fr (s + 1)) (fr + s - 8) (s + 1)) := by
  have out : ∀ y, y + 4 ≤ fr → upd (upd W fr (s + 1)) (fr + s - 8) (s + 1) y = W y := fun y hy => by
    simp only [upd, show ¬ y = fr + s - 8 by omega, show ¬ y = fr by omega, ↓reduceIte]
  have hfr8 := h.fr_mod
  refine ⟨Tiles.append.mpr ⟨fr, h.tiles, rfl, hs32, hs16, rfl⟩, h32, fun b hb => ?_, fun k hk => ?_, h.nobin,
    h.nodup, fun k a ha => ?_, fun b hb hu hx => ?_⟩
  · rcases List.mem_append.mp hb with hb | hb
    · have := h.align hb
      rw [out _ (by omega), out _ (by omega)]
      exact h.tags b hb
    · simp only [List.mem_singleton] at hb
      subst hb
      simp only [upd, Blk.tag, ↓reduceIte, show ¬ fr = fr + s - 8 by omega, and_self]
  · have hfr := h.tiles.le
    refine (h.linked k hk).frame (out _ (by simp only [slot]; omega)) fun p hp => ?_
    obtain ⟨C, hC, hCa, -, -⟩ := h.member hp
    have := h.align hC
    rw [← hCa]
    exact ⟨out _ (by omega), out _ (by omega)⟩
  · obtain ⟨C, hC, hCa, hCu, hCk⟩ := h.binned k a ha
    exact ⟨C, List.mem_append_left _ hC, hCa, hCu, hCk⟩
  · rcases List.mem_append.mp hb with hb | hb
    · exact h.free b hb hu hx
    · simp only [List.mem_singleton] at hb
      subst hb
      cases hu

/-! ## The words of blocks in use -/

/-- `W'` holds `W`'s words inside every block in use. -/
def Untouched (bs : List Blk) (W W' : Nat → Nat) : Prop :=
  ∀ b ∈ bs, b.used = true → ∀ c, c % 4 = 0 → b.addr + 8 ≤ c → c + 8 ≤ b.addr + b.size → W' c = W c

theorem Untouched.trans {bs : List Blk} {W1 W2 W3 : Nat → Nat} (h1 : Untouched bs W1 W2) (h2 : Untouched bs W2 W3) :
    Untouched bs W1 W3 := fun b hb hu c hc h8 he => (h2 b hb hu c hc h8 he).trans (h1 b hb hu c hc h8 he)

theorem Untouched.sub {bs bs' : List Blk} {W W' : Nat → Nat} (h : Untouched bs W W') (hs : ∀ b ∈ bs', b ∈ bs) :
    Untouched bs' W W' := fun b hb => h b (hs b hb)

theorem Untouched.congr {bs : List Blk} {W W' W'' : Nat → Nat} (h : Untouched bs W W')
    (hW : ∀ c, c % 4 = 0 → W'' c = W' c) : Untouched bs W W'' := fun b hb hu c hc h8 he =>
  (hW c hc).trans (h b hb hu c hc h8 he)

theorem Core.unlink_untouched (h : Core bs bins fr xs W) (j i : Nat) (hj : j < 33) (hi : i < (bins j).length) :
    Untouched bs W (eraseW W j (bins j) i) := by
  intro b hb hu c _ h8 he
  have hsp := h.spread j
  have hal := h.align hb
  have hm : ∀ p, p < (bins j).length → ∀ o, o = 8 ∨ o = 12 → c ≠ nth (bins j) p + o := by
    intro p hp o ho e
    obtain ⟨B, hB, hBa, hBu, -⟩ := h.member hp
    have := h.align hB
    have := h.own hb hB (o := c - b.addr) (o' := o) (by omega) (by omega) (by omega)
    subst this
    rw [hu] at hBu
    cases hBu
  have hn' : nth (bins j) (i + 1) ≠ 0 → i + 1 < (bins j).length := fun hn =>
    Decidable.byContradiction fun hl => hn (nth_ge (by omega))
  exact eraseW_other _ _ _ _ _ (by simp only [slot]; omega) (fun hi0 => hm (i - 1) (by omega) 8 (.inl rfl))
    (fun hn => hm (i + 1) (hn' hn) 12 (.inr rfl)) (fun hi0 => by have := hsp.1 (i - 1) (by omega); omega)

theorem Core.push_untouched {y : Nat} (h : Core bs bins fr xs W) {C : Blk} (hC : C ∈ bs) (hCy : C.addr = y)
    (hCu : C.used = false) : Untouched bs W (pushW W (flBin C.size) y) := by
  intro b hb hu c _ h8 he
  have hal := h.align hb
  have hk : flBin C.size ≤ 32 := Nat.min_le_right _ _
  have notC : ∀ o, o = 8 ∨ o = 12 → c ≠ y + o := fun o ho e => by
    have := h.align hC
    have := h.own hb hC (o := c - b.addr) (o' := o) (by omega) (by omega) (by omega)
    subst this
    rw [hu] at hCu
    cases hCu
  refine pushW_other _ _ _ _ (notC 8 (.inl rfl)) (notC 12 (.inr rfl)) (fun hn e => ?_)
    (by simp only [slot]; omega)
  have hl := (h.linked (flBin C.size) (by omega)).1
  have h0 : 0 < (bins (flBin C.size)).length :=
    Decidable.byContradiction fun h0 => hn (hl.trans (nth_ge (by omega)))
  obtain ⟨H, hH, hHa, hHu, -⟩ := h.member h0
  have := h.align hH
  have := h.own hb hH (o := c - b.addr) (o' := 12) (by omega) (by omega) (by omega)
  subst this
  rw [hu] at hHu
  cases hHu

end TranslatedAllocator
