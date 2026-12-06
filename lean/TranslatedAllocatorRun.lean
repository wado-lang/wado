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

end TranslatedAllocator
