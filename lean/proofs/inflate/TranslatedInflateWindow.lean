import TranslatedInflatePiece

/-!
# `Output::keep_window` keeps the window and lets the rest go

Between calls of `InflateStream::update` the output keeps only what a match
may reach back to: its last window once it holds two, and all of it before.
Where its array is longer than that needs, it moves to a shorter one.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateOutput TranslatedInflatePiece

namespace TranslatedInflateWindow

/-- How many bytes of an output of `n` bytes `keep_window` keeps, for a window
of `w`. -/
def keptOf (w n : Nat) : Nat := if 2 * w ≤ n then w else n

theorem kept_ite (w n : Nat) :
    (if decide (2 * w ≤ n) = true then Int32.ofNat w else Int32.ofNat n) = Int32.ofNat (keptOf w n) := by
  unfold keptOf
  by_cases h : 2 * w ≤ n <;> simp [h]

theorem keptOf_le (w n : Nat) : keptOf w n ≤ n ∧ keptOf w n ≤ 2 * w ∧ (keptOf w n = n ∨ keptOf w n = w) := by
  unfold keptOf
  split <;> omega

theorem OutG.base_le {base base' s : Nat} {pre : ByteArray} {S E : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : TranslatedInflateReserve.Arr} {out : ByteArray} {mem : Mem} (h : OutG base s pre S E Fr bytes out mem)
    (hb : base ≤ base') : OutG base' s pre S E Fr bytes out mem := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩,
    hH⟩ := h
  exact ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, by omega,
    hk⟩, hH⟩

theorem idle_le (w : Nat) : 3 * w + 273 ≤ 4 * (0 + w + 273) := by omega

/-- `keep_window` on an output starting at 0 keeps its last `keptOf` bytes, in
its own block or in a fresh one of `3 * w + 273` bytes, and keeps the table
block. The frontier moves past `base` by the bound `OutG` puts on the old
block's footprint and by the fresh block's. -/
theorem keep_window_ok {o : Output} {base Q mx w F : Nat} {E : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : TranslatedInflateReserve.Arr} {out : ByteArray} {mem : Mem} (oq : Outq o .empty 0 mx w)
    (hw15 : w ≤ 2 ^ 15) (hFr : Supported Fr [(Q, 5800)]) (h : OutG base 0 .empty [(Q, 5800)] E Fr bytes out mem)
    (hroom : base + 8 * (out.size + 273) + 1024 + wide (3 * w + 273) < 2 ^ 32) (hF : 2 ^ 30 < F) :
    ∃ bytes' mem', «core:deflate/core:deflate/Output::keep_window» (outWith o bytes out.size) mem F =
        .ok (((), outWith o bytes' (keptOf w out.size)), mem') ∧
      OutG (base + 8 * (out.size + 273) + 1024 + wide (3 * w + 273)) 0 .empty [(Q, 5800)] E Fr bytes'
        (out.extract (out.size - keptOf w out.size) out.size) mem' ∧
      mem'.cells = mem.cells ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      ∀ j, Q ≤ j → j < Q + 5800 → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩,
    hH⟩ := h
  subst e4
  have hK := keptOf_le w out.size
  simp (disch := omega) only [«core:deflate/core:deflate/Output::keep_window», outWith, oq.hwin, symbol_room,
    i32_mul, i32_lit, i32_le, i32_add, pure_bind, kept_ite, «core:linear/core:linear/LinearArray<u8>::len», e2,
    i32_sub, gt_iff_lt, i32_lt]
  have hl := hh.core.tiles.length
  have h32 := hh.core.hfr32
  have hk31 : k ≤ 32 := by
    rcases hk with ⟨rfl, -⟩ | hk
    · omega
    · have : 2 ^ k < 2 ^ 33 := by omega
      exact Nat.le_of_lt_succ ((Nat.pow_lt_pow_iff_right (by decide)).mp this)
  have hQ := hS (Q, 5800) (List.mem_singleton_self _)
  have hxs : (out.extract (out.size - keptOf w out.size) out.size).size = keptOf w out.size := by simp; omega
  rw [Nat.add_zero] at hH
  by_cases hbig : 3 * w + 273 < cap
  · simp only [hbig, decide_true, ↓reduceIte, e7, e1, Bool.false_eq_true, Bool.not_false, Bool.not_true]
    have hi31 : 3 * w + 273 < 2 ^ 31 := by omega
    have hi4 : 3 * w + 273 ≤ 4 * (0 + (out.extract (out.size - keptOf w out.size) out.size).size + 273) := by
      rw [hxs]; omega
    have hPB : (P, cap) ∈ mem.blocks := hown.resolve_right (by omega)
    have hPb := hh.block hPB
    obtain ⟨mem1, p, bs1, bins1, fr1, hu, hh1, hfr1, hbl1, hpb1, hp32, hsz1, hap1, hc1, hko1⟩ :=
      unwritten_ok mem F (3 * w + 273) hh (by omega) (by omega) (by omega) (by omega)
    have hpP : p ≠ P := by have := hap1 P cap hPB; omega
    have hpQ : p ≠ Q := by have := hap1 Q 5800 hQ.1; omega
    rw [bind_ok _ _ _ _ _ _ hu]
    simp (disch := omega) only [«core:linear/core:linear/LinearArray<u8>::copy_from», linAt,
      «core:linear/core:linear/LinearArray<u8>::len», e2, i32_le, i32_lit, Nat.zero_le, decide_true, Bool.not_true,
      Bool.true_and, i32_sub, pure_bind, «core:linear/core:linear/LinearArray<u8>::copy_from$unchecked», e1, i32_add,
      bind_assoc, Bool.false_eq_true, ↓reduceIte, Nat.add_zero,
      show out.size - keptOf w out.size ≤ cap - keptOf w out.size by omega]
    have hw1 := hh1.hwsz
    have hc := copy_runs p P (out.size - keptOf w out.size) (keptOf w out.size) F out
      (· = mem1) (fun m hm => by
        subst hm
        exact ⟨Holds.kept hH (by omega) (Nat.le_refl P) (by omega) hown fun hPB j h1 h2 => hko1 P cap hPB hpP.symm
          j h1 h2, by omega, by omega⟩) (by omega) (by omega) (by omega) mem1 rfl
    obtain ⟨mem2, ec, m0, hm0, ht, hx⟩ := hc
    subst m0
    rw [bind_ok _ _ _ _ _ _ ec]
    obtain ⟨t1, t2, t3, t4, t5, tj⟩ := ht
    have hp1 : (p, 3 * w + 273) ∈ mem1.blocks := by rw [hbl1]; exact List.mem_cons_self
    have hh2 : Heap bs1 bins1 fr1 mem2 :=
      hh1.touched ⟨t1, t2, t3, t4, t5, tj⟩ hp1 (Nat.le_refl p) (by omega)
    have hown2 : Owns mem2 P cap := .inl (by rw [t3, hbl1]; exact List.mem_cons_of_mem _ hPB)
    obtain ⟨mem3, bs3, bins3, hd, hh3, hin3, hout3⟩ := drop_ok mem2 F P cap hh2 hown2
    obtain ⟨hsz3, hc3, hko3⟩ := drop_keeps hh2 hown2 hd
    rw [bind_ok _ _ _ _ _ _ hd]
    have hQ2 : (Q, 5800) ∈ mem2.blocks := by rw [t3, hbl1]; exact List.mem_cons_of_mem _ hQ.1
    have hp2 : (p, 3 * w + 273) ∈ mem2.blocks := t3 ▸ hp1
    have hQk : ∀ j, Q ≤ j → j < Q + 5800 →
        mem3.bytes[j]! = mem.bytes[j]! ∧ mem3.written[j]! = mem.written[j]! := by
      intro j h1 h2
      have ha := hap1 Q 5800 hQ.1
      rw [(hko3 Q 5800 hQ2 hQ.2 j h1 h2).1, (hko3 Q 5800 hQ2 hQ.2 j h1 h2).2, (tj j (by omega)).1, (tj j (by omega)).2]
      exact hko1 Q 5800 hQ.1 hpQ.symm j h1 h2
    have hw3 := hh3.hwsz
    rw [show out.size - keptOf w out.size + keptOf w out.size = out.size by omega] at hx
    have hb1 : p + (3 * w + 273) ≤ mem3.bytes.size := by rw [hsz3, t1]; exact hpb1
    have hb2 : p + (3 * w + 273) ≤ mem3.written.size := by rw [hw3]; exact hb1
    refine ⟨linAt p (3 * w + 273), mem3, by rw [← oq.hwin]; rfl, ⟨p, 3 * w + 273, 3 * w + 273, rfl, rfl,
      by omega, rfl, hi31, hi4, rfl, ⟨⟨hb1, hb2, Nat.le_of_lt hp32,
      Supported.tabs hFr hF0 (by omega) hQk, ⟨by simp; omega, by simp; omega, fun k _ hk => absurd hk (by simp)⟩,
      .inl (hin3 _ hp2 hpP), fun x hx => ?_, fun x hx => ?_, bs3, bins3, fr1, 0, hh3, by omega,
      .inr (by rw [Nat.pow_zero]; omega)⟩, ?_⟩⟩, hc3.trans (t5.trans hc1), by omega, hQk⟩
    · rw [List.mem_singleton] at hx
      subst hx
      exact ⟨hin3 _ hQ2 hQ.2, hpQ.symm⟩
    · obtain ⟨hx2, hxP⟩ := hout3 x hx
      rw [t3, hbl1, List.mem_cons] at hx2
      rcases hx2 with rfl | hx2
      · exact .inl rfl
      · exact .inr ((hA x hx2).resolve_left hxP)
    · rw [Nat.add_zero, hxs]
      exact Holds.kept hx (by omega) (Nat.le_refl p) (by omega) (.inl hp2) fun _ j h1 h2 => hko3 _ _ hp2 hpP j h1 h2
  · simp only [hbig, decide_false, Bool.false_eq_true, ↓reduceIte]
    by_cases hz : 0 < out.size - keptOf w out.size
    · have hKw : keptOf w out.size = w := by
        unfold keptOf at hz ⊢; by_cases h : 2 * w ≤ out.size <;> simp [h] at hz ⊢
      have hPB : (P, cap) ∈ mem.blocks := hown.resolve_right (by omega)
      have hPb := hh.block hPB
      have hc4 : cap ≤ 4 * (0 + (out.extract (out.size - keptOf w out.size) out.size).size + 273) := by
        rw [hxs, hKw]; exact Nat.le_trans (Nat.le_of_not_lt hbig) (idle_le w)
      simp (disch := omega) only [hz, decide_true, ↓reduceIte, «core:linear/core:linear/LinearArray<u8>::copy_within»,
        «core:linear/core:linear/LinearArray<u8>::len», e2, i32_le, i32_lit, Nat.zero_le, Bool.not_true,
        Bool.true_and, i32_sub, pure_bind, «core:linear/core:linear/LinearArray<u8>::copy_within$unchecked», e1,
        i32_add, bind_assoc, Bool.false_eq_true, Nat.add_zero,
        show out.size - keptOf w out.size ≤ cap - keptOf w out.size by omega]
      have hc := copy_runs P P (out.size - keptOf w out.size) (keptOf w out.size) F out (· = mem)
        (fun m hm => by subst hm; exact ⟨hH, by omega, by omega⟩) (by omega) (by omega) (by omega) mem rfl
      obtain ⟨mem2, ec, m0, hm0, ht, hx⟩ := hc
      subst m0
      rw [bind_ok _ _ _ _ _ _ ec]
      obtain ⟨t1, t2, t3, t4, t5, tj⟩ := ht
      have hQP := hh.apart hPB hQ.1 hQ.2.symm
      have hQk : ∀ j, Q ≤ j → j < Q + 5800 → mem2.bytes[j]! = mem.bytes[j]! ∧ mem2.written[j]! = mem.written[j]! :=
        fun j h1 h2 => tj j (by omega)
      rw [show out.size - keptOf w out.size + keptOf w out.size = out.size by omega] at hx
      refine ⟨bytes, mem2, by rw [← oq.hwin]; rfl, ⟨P, cap, cap, e1, e2, by omega, rfl, e5, hc4, e7,
        ⟨⟨by omega, by omega, b3, Supported.tabs hFr hF0 (by omega) hQk,
        ⟨by simp; omega, by simp; omega, fun k _ hk => absurd hk (by simp)⟩, .inl (t3 ▸ hPB),
        fun x hx => t3 ▸ hS x hx, fun x hx => hA x (t3 ▸ hx), bs, bins, fr, k,
        hh.touched ⟨t1, t2, t3, t4, t5, tj⟩ hPB (Nat.le_refl P) (by omega), by omega, hk⟩, ?_⟩⟩, t5, by omega,
        hQk⟩
      rw [Nat.add_zero, hxs]
      exact hx
    · simp only [hz, decide_false, Bool.false_eq_true, ↓reduceIte]
      have hwhole : out.extract (out.size - keptOf w out.size) out.size = out := by
        rw [show out.size - keptOf w out.size = 0 by omega, ByteArray.extract_zero_size]
      rw [hwhole]
      refine ⟨bytes, mem, by rw [← oq.hwin]; rfl, OutG.base_le ⟨P, cap, cap, e1, e2, e3, rfl, e5, e6, e7,
        ⟨⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩, by rw [Nat.add_zero]; exact hH⟩⟩
        (by omega), rfl, Nat.le_refl _, fun _ _ _ => ⟨rfl, rfl⟩⟩

end TranslatedInflateWindow
