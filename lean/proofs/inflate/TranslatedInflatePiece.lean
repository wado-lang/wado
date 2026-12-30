import TranslatedInflateStream

/-!
# `InflateStream::decode_piece` decodes a piece of input on from where it stopped

`decode_piece` copies the bytes the last piece left unread and the new piece
into a fresh block, runs `decode_parts` on it, and gives the block back.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBlocks TranslatedInflateGrow
  TranslatedInflateOutput TranslatedInflateStream

namespace TranslatedInflatePiece

/-- A block handed out beside the output keeps it, with the new block among
those the frame may read and the frontier past `base` by the new block's
footprint. -/
theorem OutG.alloc {base s Q : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : TranslatedInflateReserve.Arr} {out : ByteArray} {mem : Mem} (F n : Nat) (hpre : pre.size ≤ s)
    (h : OutG base s pre [(Q, 5800)] E Fr bytes out mem)
    (hFr : Supported Fr [(Q, 5800)]) (hn0 : 0 < n) (hn : n < 2 ^ 31) (hF : 2 ^ 30 < F)
    (hroom : base + 8 * (s + out.size + 273) + 1024 + wide n < 2 ^ 32) :
    ∃ mem' p, «core:linear/core:linear/LinearArray<u8>::unwritten» (Int32.ofNat n) mem F = .ok (linAt p n, mem') ∧
      OutG (base + wide n) s pre (blks p n Q) E Fr bytes out mem' ∧ p ≠ Q ∧ p + n ≤ mem'.bytes.size ∧
      p + n < 2 ^ 32 ∧ mem'.cells = mem.cells ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      ∀ j, Q ≤ j → j < Q + 5800 → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩,
    hH⟩ := h
  have hl := hh.core.tiles.length
  have h32 := hh.core.hfr32
  have hk31 : k ≤ 32 := by
    rcases hk with ⟨rfl, -⟩ | hk
    · omega
    · have : 2 ^ k < 2 ^ 33 := by omega
      exact Nat.le_of_lt_succ ((Nat.pow_lt_pow_iff_right (by decide)).mp this)
  obtain ⟨mem', p, bs', bins', fr', hu, hh', hfr', hbl, hpb, hp32, hsz, hap, hc, hko⟩ :=
    unwritten_ok mem F n hh hn0 hn (by omega) (by omega)
  have hQ := hS (Q, 5800) (List.mem_singleton_self _)
  have hpQ : p ≠ Q := by have := hap Q 5800 hQ.1; omega
  have hQk : ∀ j, Q ≤ j → j < Q + 5800 → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! :=
    hko Q 5800 hQ.1 (Ne.symm hpQ)
  have hpP : p ≠ P := by
    rcases hown with hPB | ⟨rfl, -⟩
    · have := hap P B hPB; have := (hh.block hPB).2.1; omega
    · have := (hh'.block (show (p, n) ∈ mem'.blocks by rw [hbl]; exact List.mem_cons_self)).1
      omega
  have hPk : (P, B) ∈ mem.blocks → ∀ j, P ≤ j → j < P + B →
      mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := fun hPB => hko P B hPB (Ne.symm hpP)
  have hw := hh.hwsz
  have hw' := hh'.hwsz
  refine ⟨mem', p, hu, ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨by omega, by omega, b3,
    hFr mem mem' hF0 hsz fun x hx j hj1 hj2 => by
      rw [List.mem_singleton] at hx; subst hx; exact hQk j hj1 hj2,
    Holds.kept hpr (by have := hpr.1; omega) (Nat.le_refl P) (by omega) hown hPk,
    by unfold Owns; rw [hbl]; rcases hown with h' | h'; exact .inl (List.mem_cons_of_mem _ h'); exact .inr h',
    fun x hx => ?_, fun x hx => ?_, bs', bins', fr', k, hh', by omega, hk⟩,
    Holds.kept hH (by omega) (by omega) (by omega) hown hPk⟩, hpQ, hpb, hp32, hc, hsz, hQk⟩
  · simp only [blks, List.mem_cons, List.not_mem_nil, or_false] at hx
    rcases hx with rfl | rfl
    · exact ⟨by rw [hbl]; exact List.mem_cons_of_mem _ hQ.1, hQ.2⟩
    · exact ⟨by rw [hbl]; exact List.mem_cons_self, hpP⟩
  · rw [hbl, List.mem_cons] at hx
    rcases hx with rfl | hx
    · exact .inr (.inl (by simp [blks]))
    · rcases hA x hx with h' | h' | h'
      · exact .inl h'
      · rw [List.mem_singleton] at h'; subst h'; exact .inr (.inl (by simp [blks]))
      · exact .inr (.inr h')

/-- Giving the input's block back keeps the output, with the table block alone
among those the frame may read. -/
theorem OutG.drop {base s Q p n : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : TranslatedInflateReserve.Arr} {out : ByteArray} {mem : Mem} (F : Nat) (hpre : pre.size ≤ s)
    (h : OutG base s pre (blks p n Q) E Fr bytes out mem) (hFr : Supported Fr [(Q, 5800)]) (hpQ : p ≠ Q) :
    ∃ mem', «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat p, bytes := Int32.ofNat n } mem F = .ok ((), mem') ∧
      OutG base s pre [(Q, 5800)] E Fr bytes out mem' ∧ mem'.cells = mem.cells ∧
      mem'.bytes.size = mem.bytes.size ∧
      ∀ j, Q ≤ j → j < Q + 5800 → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩,
    hH⟩ := h
  have hp := hS (p, n) (by simp [blks])
  have hQ := hS (Q, 5800) (by simp [blks])
  obtain ⟨mem', bs', bins', hd, hh', hin, hout⟩ := drop_ok mem F p n hh (.inl hp.1)
  obtain ⟨hsz, hc, hko⟩ := drop_keeps hh (.inl hp.1) hd
  have hQk := hko Q 5800 hQ.1 (Ne.symm hpQ)
  have hPk : (P, B) ∈ mem.blocks → ∀ j, P ≤ j → j < P + B →
      mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := fun hPB => hko P B hPB (Ne.symm hp.2)
  have hw := hh.hwsz
  have hw' := hh'.hwsz
  refine ⟨mem', hd, ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨by omega, by omega, b3,
    hFr mem mem' hF0 (by omega) fun x hx j hj1 hj2 => by
      rw [List.mem_singleton] at hx; subst hx; exact hQk j hj1 hj2,
    Holds.kept hpr (by have := hpr.1; omega) (Nat.le_refl P) (by omega) hown hPk,
    by rcases hown with h' | h'; exact .inl (hin _ h' (Ne.symm hp.2)); exact .inr h',
    fun x hx => ?_, fun x hx => ?_, bs', bins', fr, k, hh', hfr, hk⟩,
    Holds.kept hH (by omega) (by omega) (by omega) hown hPk⟩, hc, hsz, hQk⟩
  · rw [List.mem_singleton] at hx
    subst hx
    exact ⟨hin _ hQ.1 hpQ.symm, hQ.2⟩
  · obtain ⟨hx1, hx2⟩ := hout x hx
    rcases hA x hx1 with h' | h' | h'
    · exact .inl h'
    · simp only [blks, List.mem_cons, List.not_mem_nil, or_false] at h'
      rcases h' with rfl | rfl
      · exact .inr (.inl (List.mem_singleton_self _))
      · exact absurd rfl hx2
    · exact .inr (.inr h')

end TranslatedInflatePiece
