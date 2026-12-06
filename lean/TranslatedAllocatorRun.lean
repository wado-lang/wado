import TranslatedAllocatorHeap

/-!
# The translated allocator's functions keep its heap

Each function of the translated `core:allocator`, run on memory whose words
the records hold, keeps the records, and leaves the words of every block in use
as they were.
-/

namespace TranslatedAllocator

open Wado Translated

variable {bins : Nat → List Nat} {fr : Nat}

theorem ge_u32 (a b : Nat) (ha : a < 2 ^ 32) (hb : b < 2 ^ 32) :
    (UInt32.ofNat a ≥ UInt32.ofNat b) = (b ≤ a) := u32_le b a hb ha

/-- The head of a bin is 0, or the header of a block within the heap. -/
theorem Core.head {bs : List Blk} {xs : List Nat} {W : Nat → Nat} (h : Core bs bins fr xs W) (k : Nat)
    (hk : k < 33) : W (slot k) % 4 = 0 ∧ (W (slot k) ≠ 0 → 152 ≤ W (slot k) ∧ W (slot k) + 32 ≤ fr) := by
  have hl := (h.linked k hk).1
  rw [hl]
  by_cases h0 : (bins k).length = 0
  · rw [nth_ge (by omega)]; simp
  · obtain ⟨C, hC, hCa, -, -⟩ := h.member (k := k) (i := 0) (by omega)
    have := h.align hC
    rw [← hCa]
    omega

/-- Every entry of a bin, and past its end, is 0 or the header of a block. -/
theorem Core.entry {bs : List Blk} {xs : List Nat} {W : Nat → Nat} (h : Core bs bins fr xs W) (k i : Nat) :
    nth (bins k) i = 0 ∨ nth (bins k) i % 16 = 8 ∧ 152 ≤ nth (bins k) i ∧ nth (bins k) i + 32 ≤ fr := by
  by_cases hi : i < (bins k).length
  · obtain ⟨C, hC, hCa, -, -⟩ := h.member hi
    have := h.align hC
    rw [← hCa]
    omega
  · exact .inl (nth_ge (by omega))

/-- `fl_unlink` of the `i`th block of bin `j`, on memory whose words `A` agree
with the records' `W` at that block's tag and links: the words `eraseW`
writes, over `A`. -/
theorem unlink_ok {bs : List Blk} {xs : List Nat} (mem : Mem) (F : Nat) (W A : Nat → Nat)
    (hW : ∀ c, c % 4 = 0 → wd mem c = A c) (h : Core bs bins fr xs W) (hfr : fr ≤ mem.bytes.size)
    (h32 : mem.bytes.size ≤ 2 ^ 32) (j i : Nat) (hj : j < 33) (hi : i < (bins j).length)
    (hA : ∀ o, o = 0 ∨ o = 8 ∨ o = 12 → A (nth (bins j) i + o) = W (nth (bins j) i + o)) :
    ∃ mem', «core:allocator/fl_unlink» (UInt32.ofNat (nth (bins j) i)) mem F = .ok ((), mem') ∧ Same mem mem' ∧
      ∀ c, c % 4 = 0 → wd mem' c = eraseW A j (bins j) i c := by
  obtain ⟨B, hB, hBa, hBu, hBk⟩ := h.member hi
  have hal := h.align hB
  have hl := (h.linked j hj).2 i hi
  have hn := h.entry j (i + 1)
  have hp : (if i = 0 then 0 else nth (bins j) (i - 1)) = 0 ∨
      (if i = 0 then 0 else nth (bins j) (i - 1)) % 16 = 8 ∧ 152 ≤ (if i = 0 then 0 else nth (bins j) (i - 1)) ∧
      (if i = 0 then 0 else nth (bins j) (i - 1)) + 32 ≤ fr := by
    by_cases hi0 : i = 0
    · simp only [hi0, ↓reduceIte, true_or]
    · simp only [hi0, ↓reduceIte]; exact h.entry j (i - 1)
  have ht := (h.tags B hB).1
  simp only [Blk.tag, hBu, Bool.false_eq_true, ↓reduceIte, Nat.add_zero] at ht
  rw [hBa] at hal ht
  rw [← hA 8 (by omega)] at hl
  rw [← hA 12 (by omega)] at hl
  rw [← Nat.add_zero (nth (bins j) i), ← hA 0 (by omega), Nat.add_zero] at ht
  obtain ⟨mem', e, hs, hW'⟩ := fl_unlink_ok (nth (bins j) i) mem F A hW (by omega) (by omega) (by omega) h32
    (by rw [hl.1]; omega) (by rw [hl.2]; omega) (fun _ => by rw [hl.1]; omega) (fun _ => by rw [hl.2]; omega)
    (fun _ => by rw [ht]; omega)
  refine ⟨mem', e, hs, fun c hc => ?_⟩
  rw [hW' c hc, hl.1, hl.2, ht, show 8 * (B.size / 8) = B.size by omega, hBk]
  simp only [eraseW]
  split <;> rfl

/-- `fl_unlink` of the `i`th block of bin `j`. -/
theorem take_ok {bs : List Blk} (mem : Mem) (F : Nat) (W : Nat → Nat) (hW : ∀ c, c % 4 = 0 → wd mem c = W c)
    (h : Core bs bins fr [] W) (hfr : fr ≤ mem.bytes.size) (h32 : mem.bytes.size ≤ 2 ^ 32) (j i : Nat)
    (hj : j < 33) (hi : i < (bins j).length) :
    ∃ mem', «core:allocator/fl_unlink» (UInt32.ofNat (nth (bins j) i)) mem F = .ok ((), mem') ∧ Same mem mem' ∧
      Core bs (fun k => if k = j then (bins j).eraseIdx i else bins k) fr [nth (bins j) i] (wd mem') ∧
      Untouched bs W (wd mem') := by
  obtain ⟨mem', e, hs, hE⟩ := unlink_ok mem F W W hW h hfr h32 j i hj hi fun _ _ => rfl
  exact ⟨mem', e, hs, (h.unlink j i hj hi).congr hE, (h.unlink_untouched j i hj hi).congr hE⟩

/-- `fl_carve` of a free block, unlinked: the block in use first, and the
rest, if it makes a block, free in its bin. -/
theorem carve_ok {pre post : List Blk} {B : Blk} (mem : Mem) (F : Nat) (W : Nat → Nat)
    (hW : ∀ c, c % 4 = 0 → wd mem c = W c) (h : Core (pre ++ B :: post) bins fr [B.addr] W)
    (hx : ∀ k, B.addr ∉ bins k) (hBu : B.used = false) (s r : Nat) (hs16 : s % 16 = 0) (hs32 : 32 ≤ s)
    (hsB : s ≤ B.size) (hfr : fr ≤ mem.bytes.size) (h32 : mem.bytes.size ≤ 2 ^ 32) :
    ∃ mem', «core:allocator/fl_carve» (UInt32.ofNat B.addr) (UInt32.ofNat B.size) (UInt32.ofNat s) mem F =
        .ok ((), mem') ∧ Same mem mem' ∧
      ∃ s' rest bins', s ≤ s' ∧ (∀ n ∈ rest, n.used = false) ∧
        Core (pre ++ ⟨B.addr, s', true, r⟩ :: rest ++ post) bins' fr [] (wd mem') ∧
        Untouched (pre ++ post) W (wd mem') := by
  have hB : B ∈ pre ++ B :: post := by simp
  have hal := h.align hB
  have hfr32 := h.hfr32
  have hbs : pre ++ B :: post = pre ++ [B] ++ post := by simp
  have hmid : Tiles [B] B.addr (B.addr + B.size) := ⟨rfl, hal.2.2.1, hal.2.1, rfl⟩
  have hin : ∀ m ∈ [B], ∀ k, m.addr ∉ bins k := fun m hm k => by
    simp only [List.mem_singleton] at hm; subst hm; exact hx k
  have hxs : ∀ z ∈ [B.addr], B.addr ≤ z ∧ z < B.addr + B.size := fun z hz => by
    simp only [List.mem_singleton] at hz; omega
  -- Used blocks outside `B` lie apart from it.
  obtain ⟨hpre, hpost⟩ := Tiles.seg (hbs ▸ h.tiles) hmid (by simp)
  have apart : ∀ b ∈ pre ++ post, b.addr + b.size ≤ B.addr ∨ B.addr + B.size ≤ b.addr := fun b hb => by
    rcases List.mem_append.mp hb with hb | hb
    · exact .inl (hpre.bounds b hb).2.1
    · exact .inr (hpost.bounds b hb).1
  -- What the run leaves outside `B`, for the blocks in use there.
  have untouched : ∀ W' : Nat → Nat, (∀ y, y % 4 = 0 → y + 4 ≤ B.addr ∨ B.addr + B.size ≤ y → W' y = W y) →
      Untouched (pre ++ post) W W' := fun W' hout b hb _ c hc h8 he => by
    have := apart b hb
    exact hout c hc (by omega)
  simp only [«core:allocator/fl_carve», u32_lit, u32_sub B.size s (by omega) hsB,
    ge_u32 (B.size - s) 32 (by omega) (by decide)]
  by_cases hsplit : 32 ≤ B.size - s
  · simp only [hsplit, decide_true, ↓reduceIte]
    let x := B.addr
    let rem := B.size - s
    obtain ⟨m1, e1, hs1, hW1⟩ := fl_set_tags_ok x s 1 mem F W hW (by omega) (by omega) (by omega) (by omega) h32
      (by omega) (by omega)
    obtain ⟨m2, e2, hs2, hW2⟩ := fl_set_tags_ok (x + s) rem 0 m1 F _ hW1 (by omega) (by omega) (by omega)
      (by rw [hs1.1]; omega) (by rw [hs1.1]; exact h32) (by omega) (by omega)
    let W2 := upd (upd (upd (upd W x (s + 1)) (x + s - 8) (s + 1)) (x + s) (rem + 0)) (x + s + rem - 8) (rem + 0)
    have hout : ∀ y, y % 4 = 0 → y + 4 ≤ x ∨ x + B.size ≤ y → W2 y = W y := fun y _ hy => by
      simp only [W2, upd, show ¬ y = x + s + rem - 8 by omega, show ¬ y = x + s by omega,
        show ¬ y = x + s - 8 by omega, show ¬ y = x by omega, ↓reduceIte]
    let B1 : Blk := ⟨x, s, true, r⟩
    let B2 : Blk := ⟨x + s, rem, false, 0⟩
    have hNs : Tiles [B1, B2] x (x + B.size) :=
      ⟨rfl, hs32, hs16, rfl, hsplit, show (B.size - s) % 16 = 0 by omega, show x + s + (B.size - s) = x + B.size by
        omega⟩
    have hc := h.replace hbs hmid (by simp) hin hxs (Ns := [B1, B2]) hNs W2 hout (fun n hn => by
        simp only [List.mem_cons, List.not_mem_nil, or_false] at hn
        rcases hn with rfl | rfl
        · show W2 x = s + 1 ∧ W2 (x + s - 8) = s + 1
          simp only [W2, upd, show ¬ x = x + s + rem - 8 by omega, show ¬ x = x + s by omega,
            show ¬ x = x + s - 8 by omega, show ¬ x + s - 8 = x + s + rem - 8 by omega,
            show ¬ x + s - 8 = x + s by omega, ↓reduceIte, and_self]
        · show W2 (x + s) = rem + 0 ∧ W2 (x + s + rem - 8) = rem + 0
          simp only [W2, upd, show ¬ x + s = x + s + rem - 8 by omega, ↓reduceIte, and_self])
      [x + s] (fun n hn hu => by
        simp only [List.mem_cons, List.not_mem_nil, or_false] at hn
        rcases hn with rfl | rfl
        · cases hu
        · exact List.mem_singleton_self _)
    -- `x + s` is the header of no block before the split, so of no bin's.
    have hy : ∀ k, x + s ∉ bins k := fun k hk => by
      obtain ⟨C, hC, hCa, -, -⟩ := h.binned k _ hk
      have := h.align hC
      have := h.own hB hC (o := s) (o' := 0) (by omega) (by omega) (by omega)
      subst this
      omega
    have hB2 : B2 ∈ pre ++ [B1, B2] ++ post := by simp
    have hk2 : flBin rem < 33 := by have := Nat.min_le_right ((rem - 32) / 16) 32; simp only [flBin]; omega
    obtain ⟨hh4, hh⟩ := hc.head (flBin rem) hk2
    obtain ⟨m3, e3, hs3, hW3⟩ := fl_push_ok (x + s) rem m2 F W2 hW2 (by omega) hsplit (by omega)
      (by rw [hs2.1, hs1.1]; omega) (by rw [hs2.1, hs1.1]; exact h32) (by omega) hh4
      (fun hn => by have := hh hn; rw [hs2.1, hs1.1]; omega)
    have hp := hc.push hy hB2 rfl rfl
    refine ⟨m3, ?_, hs1.trans (hs2.trans hs3), s, [B2],
      fun k => if k = flBin rem then (x + s) :: bins k else bins k, Nat.le_refl _, fun n hn => by
      simp only [List.mem_singleton] at hn; subst hn; rfl, ?_, ?_⟩
    · rw [bind_ok _ _ _ _ _ _ e1, u32_add, bind_ok _ _ _ _ _ _ e2, bind_ok _ _ _ _ _ _ e3]
      rfl
    · exact hp.congr hW3
    · refine ((untouched W2 hout).trans ?_).congr hW3
      exact (hc.push_untouched hB2 rfl rfl).sub fun b hb => by
        rcases List.mem_append.mp hb with hb | hb <;> simp [hb]
  · -- the whole block
    simp only [hsplit, decide_false, Bool.false_eq_true, ↓reduceIte]
    obtain ⟨m1, e1, hs1, hW1⟩ := fl_set_tags_ok B.addr B.size 1 mem F W hW (by omega) (by omega) (by omega)
      (by omega) h32 (by omega) (by omega)
    refine ⟨m1, ?_, hs1, B.size, [], bins, hsB, fun n hn => absurd hn List.not_mem_nil, ?_, ?_⟩
    · rw [bind_ok _ _ _ _ _ _ e1]; rfl
    · have hout : ∀ y, y % 4 = 0 → y + 4 ≤ B.addr ∨ B.addr + B.size ≤ y →
          upd (upd W B.addr (B.size + 1)) (B.addr + B.size - 8) (B.size + 1) y = W y := fun y _ hy => by
        simp only [upd, show ¬ y = B.addr + B.size - 8 by omega, show ¬ y = B.addr by omega, ↓reduceIte]
      have hc := h.replace hbs hmid (by simp) hin hxs (Ns := [⟨B.addr, B.size, true, r⟩])
        ⟨rfl, hal.2.2.1, hal.2.1, rfl⟩ _ hout (fun n hn => by
          simp only [List.mem_singleton] at hn; subst hn
          simp only [upd, Blk.tag, ↓reduceIte, show ¬ B.addr = B.addr + B.size - 8 by omega, and_self])
        [] (fun n hn hu => by simp only [List.mem_singleton] at hn; subst hn; cases hu)
      exact hc.congr hW1
    · exact (untouched _ fun y hy ho => by
        simp only [upd, show ¬ y = B.addr + B.size - 8 by omega, show ¬ y = B.addr by omega, ↓reduceIte]).congr hW1

/-- What handing out a block of at least `s` bytes at `a`, `r` of them asked
for, leaves of the records `bs` and words `W` it started from. -/
def Gave (bs : List Blk) (W : Nat → Nat) (fr : Nat) (mem : Mem) (s r a : Nat) : Prop :=
  ∃ bs' bins' s', s ≤ s' ∧ Core bs' bins' fr [] (wd mem) ∧ (⟨a, s', true, r⟩ : Blk) ∈ bs' ∧
    (∀ b, b ∈ bs' ∧ b.used = true ↔ (b ∈ bs ∧ b.used = true) ∨ b = ⟨a, s', true, r⟩) ∧
    (∀ b ∈ bs, b.used = true → b.addr + b.size ≤ a ∨ a + s' ≤ b.addr) ∧ Untouched bs W (wd mem)

/-- The block `Core.unlink` takes out is in no bin after it. -/
theorem Core.unlinked {bs : List Blk} {xs : List Nat} {W : Nat → Nat} (h : Core bs bins fr xs W) (j i : Nat)
    (hi : i < (bins j).length) (k : Nat) :
    nth (bins j) i ∉ (fun k => if k = j then (bins j).eraseIdx i else bins k) k := fun hk => by
  by_cases hkj : k = j
  · subst hkj
    simp only [↓reduceIte] at hk
    obtain ⟨p, hp, hpi, hpe⟩ := List.mem_eraseIdx_iff_getElem.mp hk
    rw [nth_lt hi] at hpe
    exact hpi ((List.Nodup.getElem_inj (h.nodup k)).mp hpe)
  · simp only [hkj, ↓reduceIte] at hk
    obtain ⟨B, hB, hBa, -, hBk⟩ := h.member hi
    obtain ⟨C, hC, hCa, -, hCk⟩ := h.binned k _ hk
    have := h.align hB; have := h.align hC
    have := h.own hB hC (o := 0) (o' := 0) (by omega) (by omega) (by omega)
    subst this
    exact hkj (hCk.symm.trans hBk)

/-- `fl_unlink` and `fl_carve` of the `i`th block of bin `j`, big enough. -/
theorem use_ok {bs : List Blk} (mem : Mem) (F : Nat) (W : Nat → Nat) (hW : ∀ c, c % 4 = 0 → wd mem c = W c)
    (h : Core bs bins fr [] W) (hfr : fr ≤ mem.bytes.size) (h32 : mem.bytes.size ≤ 2 ^ 32) (j i : Nat)
    (hj : j < 33) (hi : i < (bins j).length) (s r : Nat) (hs16 : s % 16 = 0) (hs32 : 32 ≤ s) {B : Blk}
    (hB : B ∈ bs) (hBa : B.addr = nth (bins j) i) (hsB : s ≤ B.size) :
    ∃ m1 m2, «core:allocator/fl_unlink» (UInt32.ofNat B.addr) mem F = .ok ((), m1) ∧
      «core:allocator/fl_carve» (UInt32.ofNat B.addr) (UInt32.ofNat B.size) (UInt32.ofNat s) m1 F =
        .ok ((), m2) ∧ Same mem m2 ∧ Gave bs W fr m2 s r B.addr := by
  obtain ⟨m1, e1, hs1, hc1, hu1⟩ := take_ok mem F W hW h hfr h32 j i hj hi
  obtain ⟨-, -, hBu, hBk⟩ := h.member hi
  obtain ⟨B', hB', hB'a, hB'u, hB'k⟩ := h.member hi
  have hBB : B' = B := by
    have := h.align hB; have := h.align hB'
    exact h.own hB' hB (o := 0) (o' := 0) (by omega) (by omega) (by omega)
  subst hBB
  rw [← hBa] at e1 hc1
  obtain ⟨pre, post, rfl⟩ := List.append_of_mem hB'
  have hx : ∀ k, B'.addr ∉ (fun k => if k = j then (bins j).eraseIdx i else bins k) k := fun k => by
    rw [hBa]; exact h.unlinked j i hi k
  have hfr1 : fr ≤ m1.bytes.size := by rw [hs1.1]; exact hfr
  obtain ⟨m2, e2, hs2, s', rest, bins', hss, hrest, hc2, hu2⟩ :=
    carve_ok m1 F (wd m1) (fun _ _ => rfl) hc1 hx hB'u s r hs16 hs32 hsB hfr1 (by rw [hs1.1]; exact h32)
  refine ⟨m1, m2, e1, e2, hs1.trans hs2, _, bins', s', hss, hc2, by simp, fun b => ?_, fun b hb hu => ?_, ?_⟩
  · simp only [List.mem_append, List.mem_cons]
    constructor
    · rintro ⟨(hb | rfl | hb) | hb, hu⟩
      · exact .inl ⟨.inl hb, hu⟩
      · exact .inr rfl
      · rw [hrest b hb] at hu; cases hu
      · exact .inl ⟨.inr (.inr hb), hu⟩
    · rintro (⟨hb | rfl | hb, hu⟩ | rfl)
      · exact ⟨.inl (.inl hb), hu⟩
      · rw [hB'u] at hu; cases hu
      · exact ⟨.inr hb, hu⟩
      · exact ⟨.inl (.inr (.inl rfl)), rfl⟩
  · have hal := h.align hB'
    have hb' : b ∈ pre ++ post := by
      rcases List.mem_append.mp hb with hb | hb
      · exact List.mem_append_left _ hb
      · rcases List.mem_cons.mp hb with rfl | hb
        · rw [hB'u] at hu; cases hu
        · exact List.mem_append_right _ hb
    have hap : b.addr + b.size ≤ B'.addr ∨ B'.addr + B'.size ≤ b.addr := by
      obtain ⟨hpre, hpost⟩ := Tiles.seg (show Tiles (pre ++ [B'] ++ post) 152 fr by simpa using h.tiles)
        (⟨rfl, hal.2.2.1, hal.2.1, rfl⟩ : Tiles [B'] B'.addr (B'.addr + B'.size)) (by simp)
      rcases List.mem_append.mp hb' with hb' | hb'
      · exact .inl (hpre.bounds b hb').2.1
      · exact .inr (hpost.bounds b hb').1
    have hbn : b ∈ pre ++ ⟨B'.addr, s', true, r⟩ :: rest ++ post := by
      rcases List.mem_append.mp hb' with hb' | hb' <;> simp [hb']
    have := (hc2.align hbn).2.2.1
    rcases hc2.tiles.apart hbn (show (⟨B'.addr, s', true, r⟩ : Blk) ∈ pre ++ ⟨B'.addr, s', true, r⟩ :: rest ++ post
      by simp) with e | e | e
    · rw [e] at hap; simp only at hap; omega
    · exact .inl e
    · exact .inr e
  · refine hu1.trans fun b hb hu => ?_
    rcases List.mem_append.mp hb with hb | hb
    · exact hu2 b (List.mem_append_left _ hb) hu
    · rcases List.mem_cons.mp hb with rfl | hb
      · rw [hB'u] at hu; cases hu
      · exact hu2 b (List.mem_append_right _ hb) hu

/-- A loop that steps through positions `pos i` up to `pos L`, passing each
where `P` fails and leaving at `pos L`, runs to the first position where `P`
holds, or leaves at `pos L` if there is none. -/
theorem loopN_scan {α σ : Type} (body : α × σ → M (Step (α × σ))) (pos : Nat → α) (L : Nat) (P : Nat → Prop)
    [DecidablePred P] (mem : Mem) (F : Nat) (ret : σ)
    (hskip : ∀ i, i < L → ¬ P i → body (pos i, ret) mem F = .ok (.next (pos (i + 1), ret), mem))
    (hend : body (pos L, ret) mem F = .ok (.done 0 (pos L, ret), mem)) :
    ∀ d i n, L - i = d → i ≤ L → L - i < n →
      (∀ i', i ≤ i' → i' < L → ¬ P i') ∧ loopN body n (pos i, ret) mem F = .ok ((0, (pos L, ret)), mem) ∨
      ∃ i', i ≤ i' ∧ i' < L ∧ P i' ∧ i' - i < n ∧
        loopN body n (pos i, ret) mem F = loopN body (n - (i' - i)) (pos i', ret) mem F := by
  intro d
  induction d with
  | zero =>
    intro i n hd hi hn
    obtain ⟨m, rfl⟩ : ∃ m, n = m + 1 := ⟨n - 1, by omega⟩
    have hiL : i = L := by omega
    subst hiL
    refine .inl ⟨fun i' h1 h2 => absurd h2 (by omega), ?_⟩
    simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, hend]
    rfl
  | succ d ih =>
    intro i n hd hi hn
    by_cases hP : P i
    · exact .inr ⟨i, Nat.le_refl _, by omega, hP, by omega, by rw [Nat.sub_self, Nat.sub_zero]⟩
    obtain ⟨m, rfl⟩ : ∃ m, n = m + 1 := ⟨n - 1, by omega⟩
    have e : loopN body (m + 1) (pos i, ret) mem F = loopN body m (pos (i + 1), ret) mem F := by
      simp only [loopN, bind, StateT.bind, ReaderT.bind, Except.bind, hskip i (by omega) hP]
    rw [e]
    rcases ih (i + 1) m (by omega) (by omega) (by omega) with ⟨hn', h'⟩ | ⟨i', h1, h2, h3, h4, h5⟩
    · refine .inl ⟨fun i' h1 h2 => ?_, h'⟩
      by_cases hi' : i' = i
      · exact hi' ▸ hP
      · exact hn' i' (by omega) h2
    · exact .inr ⟨i', by omega, h2, h3, by omega, by rw [h5, show m - (i' - (i + 1)) = m + 1 - (i' - i) by omega]⟩

end TranslatedAllocator
