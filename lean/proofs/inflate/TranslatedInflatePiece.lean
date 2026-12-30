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
      OutG (base + wide n) s pre (blks p n Q) E Fr bytes out mem' ∧ (Q + 5800 ≤ p ∨ p + n ≤ Q) ∧
      p + n ≤ mem'.bytes.size ∧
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
  have hap' := hap Q 5800 hQ.1
  have hpQ : p ≠ Q := by omega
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
    Holds.kept hH (by omega) (by omega) (by omega) hown hPk⟩, hap', hpb, hp32, hc, hsz, hQk⟩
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

/-- `decode_piece` up to `decode_parts`: a block of the bytes `u` the list
`ul` holds and the `piece` the slice holds from `at`, beside the output. -/
theorem piece_fill {base s Q : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : TranslatedInflateReserve.Arr} {out : ByteArray} {mem : Mem} (F : Nat) (hpre : pre.size ≤ s)
    (h : OutG base s pre [(Q, 5800)] E Fr bytes out mem) (hFr : Supported Fr [(Q, 5800)]) (ul : TranslatedLinear.Bytes)
    (u piece : ByteArray) (hu : HoldsBytes ul.repr ul.used u) (r : Array UInt8) (a0 b0 «at» : Nat)
    (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!) (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30)
    (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size) (hn0 : 0 < piece.size)
    (hn : u.size + piece.size < 2 ^ 30) (hF : 2 ^ 30 < F)
    (hroom : base + 8 * (s + out.size + 273) + 1024 + wide (u.size + piece.size) < 2 ^ 32) :
    ∃ p mem1 mem2 mem3,
      «core:linear/core:linear/LinearArray<u8>::unwritten» (Int32.ofNat (u.size + piece.size)) mem F =
        .ok (linAt p (u.size + piece.size), mem1) ∧
      «core:linear/core:linear/LinearArray<u8>::write_bytes» (linAt p (u.size + piece.size)) (Int32.ofNat 0)
        (byteSlice ul) (Int32.ofNat 0) (Int32.ofNat u.size) mem1 F =
        .ok (((), linAt p (u.size + piece.size)), mem2) ∧
      «core:linear/core:linear/LinearArray<u8>::write_bytes» (linAt p (u.size + piece.size)) (Int32.ofNat u.size)
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size)
        mem2 F = .ok (((), linAt p (u.size + piece.size)), mem3) ∧
      OutG (base + wide (u.size + piece.size)) s pre (blks p (u.size + piece.size) Q) E Fr bytes out mem3 ∧
      Holds p (u ++ piece) 0 (u ++ piece).size mem3 ∧ (Q + 5800 ≤ p ∨ p + (u.size + piece.size) ≤ Q) ∧
      p + (u.size + piece.size) < 2 ^ 32 ∧ mem3.cells = mem.cells ∧ mem.bytes.size ≤ mem3.bytes.size ∧
      ∀ j, Q ≤ j → j < Q + 5800 → mem3.bytes[j]! = mem.bytes[j]! ∧ mem3.written[j]! = mem.written[j]! := by
  obtain ⟨mem1, p, hun, hO1, hap, hpb, hp32, hc1, hsz1, hQ1⟩ :=
    OutG.alloc F (u.size + piece.size) hpre h hFr (by omega) (by omega) hF hroom
  have hw1 : p + (u.size + piece.size) ≤ mem1.written.size := by
    obtain ⟨_, _, _, -, -, -, -, -, -, -, ⟨-, -, -, -, -, -, -, -, bs, bins, fr, k, hh, -⟩, -⟩ := hO1
    rw [hh.hwsz]; exact hpb
  have hsl : byteSlice ul = { repr := ul.repr, start := Int32.ofNat 0, «end» := Int32.ofNat u.size } := by
    simp only [byteSlice, hu.hu]; rfl
  obtain ⟨mem2, e2, hc2⟩ := write_bytes_runs (linAt p (u.size + piece.size)) p _ rfl rfl ul.repr 0 u.size 0 0 u F
    mem1 (fun k hk => by simpa using hu.hd k hk) (Nat.zero_le _) (by omega) (by omega) hu.hsz (by omega) (by omega)
    (by omega) (by omega) mem1 ⟨⟨by omega, by omega, fun _ _ h => absurd h (Nat.not_lt_zero _)⟩,
      Touched.refl _ _ _, by omega, by omega⟩
  obtain ⟨hH2, ht2, -, -⟩ := hc2
  obtain ⟨mem3, e3, hc3⟩ := write_bytes_runs (linAt p (u.size + piece.size)) p _ rfl rfl r a0 b0 u.size «at» piece
    F mem2 hd hab hb0 hs hr (by omega) (by omega) (by omega) (by omega) mem2
    ⟨⟨by have := ht2.1; omega, by omega, fun _ _ h => absurd h (Nat.not_lt_zero _)⟩, Touched.refl _ _ _,
      by have := ht2.1; omega, by have := ht2.2.1; omega⟩
  obtain ⟨hH3, ht3, -, -⟩ := hc3
  have ht2' : Touched p (u.size + piece.size) mem1 mem2 := ht2.widen (by omega) (by omega)
  have ht3' : Touched p (u.size + piece.size) mem2 mem3 := ht3.widen (by omega) (by omega)
  have hQt : ∀ {m m' : Mem}, Touched p (u.size + piece.size) m m' → ∀ j, Q ≤ j → j < Q + 5800 →
      m'.bytes[j]! = m.bytes[j]! ∧ m'.written[j]! = m.written[j]! := fun ht j h1 h2 => ht.2.2.2.2.2 j (by omega)
  have hFt : ∀ {m m' : Mem}, Touched p (u.size + piece.size) m m' → Fr m → Fr m' := fun ht hm =>
    hFr _ _ hm (Nat.le_of_eq ht.1.symm) fun x hx j h1 h2 => by
      rw [List.mem_singleton] at hx; subst hx; exact hQt ht j h1 h2
  have hpin : (p, u.size + piece.size) ∈ blks p (u.size + piece.size) Q := by simp [blks]
  have hO3 := OutG.touched hpre (OutG.touched hpre hO1 ht2' hpin (Nat.le_refl _) (Nat.le_refl _) (hFt ht2'))
    ht3' hpin (Nat.le_refl _) (Nat.le_refl _) (hFt ht3')
  rw [Nat.add_zero] at hH2
  refine ⟨p, mem1, mem2, mem3, hun, hsl ▸ e2, e3, hO3,
    Holds.append (Holds.touched ht3 (by omega) hH2) hH3, hap, hp32, ?_, ?_, fun j h1 h2 => ?_⟩
  · rw [ht3.2.2.2.2.1, ht2.2.2.2.2.1, hc1]
  · rw [ht3.1, ht2.1]; exact hsz1
  · rw [(hQt ht3' j h1 h2).1, (hQt ht3' j h1 h2).2, (hQt ht2' j h1 h2).1, (hQt ht2' j h1 h2).2]
    exact hQ1 j h1 h2

end TranslatedInflatePiece
