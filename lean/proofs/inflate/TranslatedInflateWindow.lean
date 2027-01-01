import TranslatedInflatePiece

/-!
# `Output::keep_window` keeps the window and lets the rest go

Between calls of `InflateStream::update` the output keeps only what a match
may reach back to: its last window once it holds two, and all of it before.
It keeps its array, moving the window to the array's start.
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

/-- `keep_window` on an output starting at 0 keeps its last `keptOf` bytes at
the start of its own block, and every block of `S`, where `base` counts for the
output it had. -/
theorem keep_window_ok {o : Output} {base mx w F : Nat} {S E : List (Nat × Nat)}
    {bytes : TranslatedInflateReserve.Arr} {out : ByteArray} {mem : Mem} (oq : Outq o .empty 0 mx w)
    (hw15 : w ≤ 2 ^ 15) (h : OutG base 0 .empty S E (fun _ => True) bytes out mem)
    (hb : 8 * (out.size + 273) ≤ base) :
    ∃ mem', «core:deflate/core:deflate/Output::keep_window» (outWith o bytes out.size) mem F =
        .ok (((), outWith o bytes (keptOf w out.size)), mem') ∧
      OutG base 0 .empty S E (fun _ => True) bytes
        (out.extract (out.size - keptOf w out.size) out.size) mem' ∧
      mem'.cells = mem.cells ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      ∀ x ∈ S, ∀ j, x.1 ≤ j → j < x.1 + x.2 → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, -, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩,
    hH⟩ := h
  subst e4
  have hK := keptOf_le w out.size
  have hxs : (out.extract (out.size - keptOf w out.size) out.size).size = keptOf w out.size := by simp; omega
  have hc6 : Capped base 0 (out.extract (out.size - keptOf w out.size) out.size).size cap :=
    e6.keep (by rw [Nat.zero_add]; exact hb) _ _
  simp (disch := omega) only [«core:deflate/core:deflate/Output::keep_window», outWith, oq.hwin, i32_mul,
    i32_lit, ge_iff_le, i32_le, i32_sub, kept_ite, gt_iff_lt, i32_lt]
  rw [Nat.add_zero] at hH
  by_cases hz : 0 < out.size - keptOf w out.size
  · have hPB : (P, cap) ∈ mem.blocks := hown.resolve_right (by omega)
    have hPb := hh.block hPB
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
    have hSk : ∀ x ∈ S, ∀ j, x.1 ≤ j → j < x.1 + x.2 →
        mem2.bytes[j]! = mem.bytes[j]! ∧ mem2.written[j]! = mem.written[j]! := fun x hx j h1 h2 => by
      have hxP := hh.apart hPB (hS x hx).1 (hS x hx).2.symm
      exact tj j (by omega)
    rw [show out.size - keptOf w out.size + keptOf w out.size = out.size by omega] at hx
    refine ⟨mem2, by rw [← oq.hwin]; rfl, ⟨P, cap, cap, e1, e2, by omega, rfl, e5, hc6, e7,
      ⟨⟨by omega, by omega, b3, trivial, Holds.empty (by omega) (by omega), .inl (t3 ▸ hPB),
      fun x hx => t3 ▸ hS x hx, fun x hx => hA x (t3 ▸ hx), bs, bins, fr, k,
      hh.touched ⟨t1, t2, t3, t4, t5, tj⟩ hPB (Nat.le_refl P) (by omega), hfr, hk⟩, ?_⟩⟩, t5, by omega, hSk⟩
    rw [Nat.add_zero, hxs]
    exact hx
  · simp only [hz, decide_false, Bool.false_eq_true, ↓reduceIte]
    have hwhole : out.extract (out.size - keptOf w out.size) out.size = out := by
      rw [show out.size - keptOf w out.size = 0 by omega, ByteArray.extract_zero_size]
    rw [hwhole] at hc6 ⊢
    refine ⟨mem, by rw [← oq.hwin]; rfl, ⟨P, cap, cap, e1, e2, e3, rfl, e5, hc6, e7,
      ⟨⟨b1, b2, b3, trivial, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩, by rw [Nat.add_zero]; exact hH⟩⟩,
      rfl, Nat.le_refl _, fun _ _ _ _ _ => ⟨rfl, rfl⟩⟩

end TranslatedInflateWindow
