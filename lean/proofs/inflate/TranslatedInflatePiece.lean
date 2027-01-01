import TranslatedInflateGzip
import TranslatedInflateResume
import Zlib.Shift

/-!
# `InflateStream::decode_piece` decodes a piece of input on from where it stopped

`decode_piece` copies the bytes the last piece left unread and the new piece
into the stream's staging array, grown where it lacks room, runs
`decode_parts` on it, and puts the array back in the stream.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateFast TranslatedInflateOutput TranslatedInflateStream
  TranslatedInflateGzip TranslatedInflateResume TranslatedInflateNew TranslatedInflateReserve

namespace TranslatedInflatePiece

/-- A frame on the table block alone holds where that block keeps its bytes. -/
theorem Supported.tabs {Fr : Mem → Prop} {Q : Nat} {mem mem' : Mem} (hFr : Supported Fr [(Q, 5800)])
    (h : Fr mem) (hsz : mem.bytes.size ≤ mem'.bytes.size)
    (hQ : ∀ j, Q ≤ j → j < Q + 5800 → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]!) :
    Fr mem' :=
  hFr mem mem' h hsz fun x hx j h1 h2 => by rw [List.mem_singleton] at hx; subst hx; exact hQ j h1 h2

/-- A stream that has a staging block: one that has staged a byte. -/
def Staged (z : IS) : Prop := z.staging.block.bytes ≠ Int32.ofNat 0

/-- The staging array between calls: `C` bytes at `Sp`, no block where `C = 0`,
the first `L` of them in use. -/
abbrev stagedAt (Sp C L : Nat) : Lin := { linAt Sp C with len := Int32.ofNat L }

/-- The blocks a stream's frame may read between calls: the table block, and
the staging block where there is one. -/
def held (Q Sp C : Nat) : List (Nat × Nat) := if C = 0 then [(Q, 5800)] else blks Sp C Q

theorem tabs_held (Q Sp C : Nat) : (Q, 5800) ∈ held Q Sp C := by
  unfold held blks; split <;> simp

/-- The staging array `a` of a stream no call of which stages more than `T`
bytes: `C` bytes at `Sp`, grown `kc` times, each growth at least doubling it,
and no more than twice `T`. -/
def Staging (T : Nat) (a : Lin) (Sp C kc : Nat) : Prop :=
  ∃ L, a = stagedAt Sp C L ∧ L ≤ C ∧ C ≤ 2 * T ∧ T < 2 ^ 30 ∧ (C = 0 → Sp = 0) ∧
    (kc = 0 ∧ C = 0 ∨ 2 ^ kc ≤ 2 * C)

/-- A staged stream's staging block holds bytes. -/
theorem Staging.ne {T : Nat} {z : IS} {Sp C kc : Nat} (h : Staging T z.staging Sp C kc) (hs : Staged z) :
    C ≠ 0 := by
  obtain ⟨L, hL, -⟩ := h
  rintro rfl
  exact hs (by rw [hL])

/-- A staging array whose block holds bytes stages a stream. -/
theorem Staging.staged {T : Nat} {a : Lin} {Sp C kc : Nat} (h : Staging T a Sp C kc) (hC : 0 < C) :
    a.block.bytes ≠ Int32.ofNat 0 := by
  obtain ⟨L, hL, -, hC2, hT, -⟩ := h
  rw [hL]
  intro he
  have := i32_ofNat_inj he (by omega) (by decide)
  omega

/-- An unstaged stream's staging array is the empty one it opened with. -/
theorem Staging.unstaged {T : Nat} {z : IS} {Sp C kc : Nat} (h : Staging T z.staging Sp C kc) (hs : ¬ Staged z) :
    z.staging = stagedAt 0 0 0 ∧ C = 0 := by
  have hC : C = 0 := Nat.eq_zero_of_not_pos fun h0 => hs (h.staged h0)
  obtain ⟨L, hL, hLC, -, -, hC0, -⟩ := h
  subst hC
  rw [hL, hC0 rfl, show L = 0 by omega]
  exact ⟨rfl, rfl⟩

/-- A staging block has grown at most 31 times. -/
theorem Staging.kc {T : Nat} {a : Lin} {Sp C kc : Nat} (h : Staging T a Sp C kc) : 2 * C + 32 * kc ≤ 4 * T + 992 := by
  obtain ⟨_, _, _, hC, hT, _, hk⟩ := h
  have : kc ≤ 31 := by
    rcases hk with ⟨rfl, -⟩ | hk
    · omega
    · exact Nat.le_of_lt_succ ((Nat.pow_lt_pow_iff_right (by decide)).mp (show 2 ^ kc < 2 ^ 32 by omega))
  omega

theorem Staging.mono {T T' : Nat} {a : Lin} {Sp C kc : Nat} (h : Staging T a Sp C kc) (hT : T ≤ T')
    (hT' : T' < 2 ^ 30) : Staging T' a Sp C kc :=
  let ⟨L, h1, h2, h3, _, h5, h6⟩ := h
  ⟨L, h1, h2, by omega, hT', h5, h6⟩

/-- A staging block no more than twice `T` that grows for `n ≤ T` bytes it
lacks grows to no more than twice `T`, and at least doubles. -/
theorem stage_grows {C n T : Nat} (hCn : C < n) (hn : n ≤ T) (hT : T < 2 ^ 30) :
    n ≤ grownSize C n ∧ 2 * C ≤ grownSize C n ∧ grownSize C n ≤ 2 * T := by
  simp only [grownSize, Nat.max_def]
  split <;> (try split) <;> omega

/-- The frontier past the output, beside a staging block grown for a call. -/
theorem stage_room {base T T' X a c B k : Nat} (ha : a ≤ 4 * T' + 992) (hB : 2 * B ≤ base + c + 8 * X)
    (hc : c ≤ 4 * T + 992) (hT : T ≤ T') (hk : k ≤ 32)
    (hroom : 2 * (base + 4 * T' + 1024) + 8 * X + 1024 < 2 ^ 32) : base + a + 2 * B + 32 * k < 2 ^ 32 := by
  omega

/-- The frontier past the staging block and the output as it grows in a call. -/
theorem stage_mem {base T a M : Nat} (ha : a ≤ 4 * T + 992) (h : base + 4 * T + 1024 + M + 1024 < 2 ^ 32) :
    base + a + M + 1024 < 2 ^ 32 := by
  omega

/-- The staging array truncated, lengthened to `n` bytes, grows where it lacks
them, and keeps the output beside it, with the frontier past `base` by twice
the new block and 32 bytes for each of its growths. -/
theorem stage_ok {base T T' Q s n : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : Arr} {out : ByteArray} {mem : Mem} (F : Nat) {a : Lin} {Sp C kc : Nat} (hpre : pre.size ≤ s)
    (ha : Staging T a Sp C kc) (hSQ : C = 0 ∨ Sp ≠ Q)
    (h : OutG (base + 2 * C + 32 * kc) s pre (held Q Sp C) E Fr bytes out mem)
    (hFr : Supported Fr [(Q, 5800)]) (hnz : 0 < n ∨ C ≠ 0) (hn : n ≤ T') (hT : T ≤ T') (hT' : T' < 2 ^ 30)
    (hF : 2 ^ 30 < F) (hroom : 2 * (base + 4 * T' + 1024) + 8 * (s + out.size + 273) + 1024 < 2 ^ 32) :
    ∃ Sp' C' kc' mem',
      «core:linear/core:linear/LinearArray<u8>::lengthen» { a with len := Int32.ofNat 0 } (Int32.ofNat n) mem F =
        .ok (((), stagedAt Sp' C' n), mem') ∧ Staging T' (stagedAt Sp' C' n) Sp' C' kc' ∧ n ≤ C' ∧ C ≤ C' ∧
      OutG (base + 2 * C' + 32 * kc') s pre (blks Sp' C' Q) E Fr bytes out mem' ∧ (Q + 5800 ≤ Sp' ∨ Sp' + C' ≤ Q) ∧
      Sp' + C' ≤ mem'.bytes.size ∧ Sp' + C' < 2 ^ 32 ∧ mem'.cells = mem.cells ∧ mem.bytes.size ≤ mem'.bytes.size ∧
      ∀ j, Q ≤ j → j < Q + 5800 → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := by
  have hkc := ha.kc
  obtain ⟨L, rfl, hLC, hC2, -, hC0, hk2⟩ := ha
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7,
    ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩, hH⟩ := h
  obtain ⟨hQb, hQP⟩ := hS _ (tabs_held Q Sp C)
  have hQ0 := (hh.block hQb).1
  by_cases hCn : n ≤ C
  · have hC : C ≠ 0 := by omega
    have hheld : held Q Sp C = blks Sp C Q := by simp [held, hC]
    have hSp := hS (Sp, C) (by rw [hheld]; simp [blks])
    have hap := hh.apart hSp.1 hQb (hSQ.resolve_left hC)
    have hSb := hh.block hSp.1
    refine ⟨Sp, C, kc, mem, lengthen_fits mem F _ Sp C 0 n rfl rfl (Nat.zero_le _) hCn (by omega),
      ⟨n, rfl, hCn, by omega, hT', hC0, hk2⟩, hCn, Nat.le_refl _,
      ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hown, hheld ▸ hS, hheld ▸ hA, bs, bins, fr, k,
        hh, hfr, hk⟩, hH⟩, hap.symm, hSb.2.2.1, hSb.2.2.2, rfl, Nat.le_refl _, fun _ _ _ => ⟨rfl, rfl⟩⟩
  have hCn' : C < n := by omega
  obtain ⟨hGn, h2C, hG2⟩ := stage_grows hCn' hn hT'
  have hQSp : Q ≠ Sp := by
    rcases hSQ with hC | hne
    · rw [hC0 hC]; omega
    · exact Ne.symm hne
  have hPSp : (P, B) ∈ mem.blocks → P ≠ Sp := fun hPB => by
    by_cases hC : C = 0
    · rw [hC0 hC]; have := (hh.block hPB).1; omega
    · exact Ne.symm (hS (Sp, C) (by simp [held, hC, blks])).2
  have hown' : Owns mem Sp C := by
    by_cases hC : C = 0
    · exact .inr ⟨hC0 hC, hC⟩
    · exact .inl (hS (Sp, C) (by simp [held, hC, blks])).1
  have hk32 := growths_le hk e5
  have hB2 : 2 * B ≤ base + (2 * C + 32 * kc) + 8 * (s + out.size + 273) := by
    rw [← Nat.add_assoc base]; exact e6.le
  have hw := wide_le (grownSize C n)
  have hl := hh.core.tiles.length
  have h32 := hh.core.hfr32
  have hkc' : 2 ^ (kc + 1) ≤ 2 * grownSize C n := by
    rw [Nat.pow_succ]
    rcases hk2 with ⟨rfl, -⟩ | hk2 <;> omega
  have hkn := Staging.kc (T := T') (a := stagedAt 0 (grownSize C n) n)
    ⟨n, rfl, hGn, hG2, hT', fun _ => rfl, .inr hkc'⟩
  have hfrC : fr + wide (grownSize C n) ≤ base + 2 * grownSize C n + 32 * (kc + 1) + 2 * B + 32 * k := by omega
  have hroom' : fr + wide (grownSize C n) < 2 ^ 32 := by
    have := stage_room (base := base) (c := 2 * C + 32 * kc) (X := s + out.size + 273) hkn hB2 hkc hT hk32 hroom
    omega
  obtain ⟨mem', p, bs', bins', fr', e, hh', hfr', hsz, hbl, -, -, hce, -, hko⟩ :=
    lengthen_grows mem F { stagedAt Sp C L with len := Int32.ofNat 0 } Sp C 0 n hh rfl rfl hown' (Nat.zero_le _) hCn'
      (by omega)
      (by omega) hroom'
  have hpb := hh'.block (show (p, grownSize C n) ∈ mem'.blocks by rw [hbl]; exact List.mem_cons_self)
  have hQk := hko Q 5800 hQb hQSp
  have hPk : (P, B) ∈ mem.blocks → ∀ j, P ≤ j → j < P + B →
      mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! := fun hPB => (hko P B hPB (hPSp hPB)).2
  have hpP : p ≠ P := by
    rcases hown with hPB | ⟨rfl, -⟩
    · have := (hko P B hPB (hPSp hPB)).1; have := (hh.block hPB).2.1; omega
    · omega
  have hwz := hh.hwsz
  have hwz' := hh'.hwsz
  refine ⟨p, grownSize C n, kc + 1, mem', e, ⟨n, rfl, hGn, hG2, hT', fun h => by omega, .inr hkc'⟩, hGn, by omega,
    ⟨P, B, cap, e1, e2, e3, e4, e5, e6.mono (by omega) (Nat.le_refl _), e7, ⟨by omega, by omega, b3,
      Supported.tabs hFr hF0 hsz hQk.2,
      Holds.kept hpr (by have := hpr.1; omega) (Nat.le_refl P) (by omega) hown hPk,
      ?_, fun x hx => ?_, fun x hx => ?_, bs', bins', fr', k, hh', by omega, hk⟩,
      Holds.kept hH (by omega) (by omega) (by omega) hown hPk⟩, hQk.1, hpb.2.2.1, hpb.2.2.2, hce, hsz, hQk.2⟩
  · rcases hown with hPB | h'
    · exact .inl (by rw [hbl]; exact List.mem_cons_of_mem _ (List.mem_filter.mpr ⟨hPB, by simp [hPSp hPB]⟩))
    · exact .inr h'
  · simp only [blks, List.mem_cons, List.not_mem_nil, or_false] at hx
    rcases hx with rfl | rfl
    · exact ⟨by rw [hbl]; exact List.mem_cons_of_mem _ (List.mem_filter.mpr ⟨hQb, by simp [hQSp]⟩), hQP⟩
    · exact ⟨by rw [hbl]; exact List.mem_cons_self, hpP⟩
  · rw [hbl, List.mem_cons] at hx
    rcases hx with rfl | hx
    · exact .inr (.inl (by simp [blks]))
    · obtain ⟨hx1, hx2⟩ := List.mem_filter.mp hx
      rcases hA x hx1 with h' | h' | h'
      · exact .inl h'
      · unfold held at h'
        split at h'
        · rw [List.mem_singleton] at h'; subst h'; exact .inr (.inl (by simp [blks]))
        · simp only [blks, List.mem_cons, List.not_mem_nil, or_false] at h'
          rcases h' with rfl | rfl
          · exact .inr (.inl (by simp [blks]))
          · simp at hx2
      · exact .inr (.inr h')

/-- The output as `OutG` holds it between calls, beside the staging array `a`
of a stream no call of which stages more than `T` bytes: the frontier past
`base` by twice the staging block and 32 bytes for each of its growths. -/
def OutS (base T Q : Nat) (a : Lin) (s : Nat) (pre : ByteArray) (E : List (Nat × Nat)) (bytes : Arr)
    (out : ByteArray) (mem : Mem) : Prop :=
  ∃ Sp C kc, Staging T a Sp C kc ∧ (C = 0 ∨ Sp ≠ Q) ∧
    OutG (base + 2 * C + 32 * kc) s pre (held Q Sp C) E (fun _ => True) bytes out mem

theorem OutS.mono {base base' T T' Q s : Nat} {a : Lin} {pre : ByteArray} {E : List (Nat × Nat)} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (h : OutS base T Q a s pre E bytes out mem) (hb : base ≤ base') (hT : T ≤ T')
    (hT' : T' < 2 ^ 30) : OutS base' T' Q a s pre E bytes out mem :=
  let ⟨Sp, C, kc, h1, h2, h3⟩ := h
  ⟨Sp, C, kc, h1.mono hT hT', h2, OutG.base_le h3 (by omega)⟩

/-- An output beside the empty staging array a stream opens with. -/
theorem OutS.empty {base T Q s : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {bytes : Arr} {out : ByteArray}
    {mem : Mem} (hT : T < 2 ^ 30) (h : OutG base s pre [(Q, 5800)] E (fun _ => True) bytes out mem) :
    OutS base T Q (linAt 0 0) s pre E bytes out mem :=
  ⟨0, 0, 0, ⟨0, rfl, Nat.le_refl _, Nat.zero_le _, hT, fun _ => rfl, .inl ⟨rfl, rfl⟩⟩, .inl rfl, h⟩

/-- `decode_piece` up to `decode_parts`: the staging array lengthened to hold
the bytes `u` the list `ul` holds and the `piece` the slice holds from `at`,
beside the output. -/
theorem piece_fill {base T T' s Q : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : Arr} {out : ByteArray} {mem : Mem} (F : Nat) {a : Lin} {Sp C kc : Nat} (hpre : pre.size ≤ s)
    (ha : Staging T a Sp C kc) (hSQ : C = 0 ∨ Sp ≠ Q)
    (h : OutG (base + 2 * C + 32 * kc) s pre (held Q Sp C) E Fr bytes out mem)
    (hFr : Supported Fr [(Q, 5800)]) (ul : TranslatedLinear.Bytes)
    (u piece : ByteArray) (hu : HoldsBytes ul.repr ul.used u) (r : Array UInt8) (a0 b0 «at» : Nat)
    (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!) (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30)
    (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size)
    (hnz : 0 < u.size + piece.size ∨ C ≠ 0) (hn : u.size + piece.size ≤ T') (hT : T ≤ T') (hT' : T' < 2 ^ 30) (hF : 2 ^ 30 < F)
    (hroom : 2 * (base + 4 * T' + 1024) + 8 * (s + out.size + 273) + 1024 < 2 ^ 32) :
    ∃ Sp' C' kc' mem1 mem2 mem3,
      «core:linear/core:linear/LinearArray<u8>::lengthen» { a with len := Int32.ofNat 0 }
        (Int32.ofNat (u.size + piece.size)) mem F =
        .ok (((), stagedAt Sp' C' (u.size + piece.size)), mem1) ∧
      «core:linear/core:linear/LinearArray<u8>::write_bytes» (stagedAt Sp' C' (u.size + piece.size)) (Int32.ofNat 0)
        (byteSlice ul) (Int32.ofNat 0) (Int32.ofNat u.size) mem1 F =
        .ok (((), stagedAt Sp' C' (u.size + piece.size)), mem2) ∧
      «core:linear/core:linear/LinearArray<u8>::write_bytes» (stagedAt Sp' C' (u.size + piece.size))
        (Int32.ofNat u.size)
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size)
        mem2 F = .ok (((), stagedAt Sp' C' (u.size + piece.size)), mem3) ∧
      Staging T' (stagedAt Sp' C' (u.size + piece.size)) Sp' C' kc' ∧ u.size + piece.size ≤ C' ∧ 0 < C' ∧
      OutG (base + 2 * C' + 32 * kc') s pre (blks Sp' C' Q) E Fr bytes out mem3 ∧
      Holds Sp' (u ++ piece) 0 (u ++ piece).size mem3 ∧ (Q + 5800 ≤ Sp' ∨ Sp' + C' ≤ Q) ∧
      Sp' + C' < 2 ^ 32 ∧ (∃ bs bins fr, Heap bs bins fr mem1) ∧ mem3.cells = mem.cells ∧
      mem.bytes.size ≤ mem3.bytes.size ∧
      ∀ j, Q ≤ j → j < Q + 5800 → mem3.bytes[j]! = mem.bytes[j]! ∧ mem3.written[j]! = mem.written[j]! := by
  obtain ⟨Sp', C', kc', mem1, e1, hS1, hnC, hCC, hO1, hap, hpb, hp32, hc1, hsz1, hQ1⟩ :=
    stage_ok F hpre ha hSQ h hFr hnz hn hT hT' hF hroom
  obtain ⟨bs1, bins1, fr1, hh1⟩ : ∃ bs bins fr, Heap bs bins fr mem1 := by
    obtain ⟨_, _, _, -, -, -, -, -, -, -, ⟨-, -, -, -, -, -, -, -, bs, bins, fr, k, hh, -⟩, -⟩ := hO1
    exact ⟨bs, bins, fr, hh⟩
  have hw1 : Sp' + C' ≤ mem1.written.size := by rw [hh1.hwsz]; exact hpb
  have hsl : byteSlice ul = { repr := ul.repr, start := Int32.ofNat 0, «end» := Int32.ofNat u.size } := by
    simp only [byteSlice, hu.hu]; rfl
  obtain ⟨mem2, e2, hc2⟩ := write_bytes_runs (stagedAt Sp' C' (u.size + piece.size)) Sp' _ rfl rfl ul.repr 0 u.size 0
    0 u F mem1 (fun k hk => by simpa using hu.hd k hk) (Nat.zero_le _) (by omega) (by omega) hu.hsz (by omega)
    (by omega) (by omega) (by omega) mem1 ⟨⟨by omega, by omega, fun _ _ h => absurd h (Nat.not_lt_zero _)⟩,
      Touched.refl _ _ _, by omega, by omega⟩
  obtain ⟨hH2, ht2, -, -⟩ := hc2
  obtain ⟨mem3, e3, hc3⟩ := write_bytes_runs (stagedAt Sp' C' (u.size + piece.size)) Sp' _ rfl rfl r a0 b0 u.size
    «at» piece F mem2 hd hab hb0 hs hr (by omega) (by omega) (by omega) (by omega) mem2
    ⟨⟨by have := ht2.1; omega, by omega, fun _ _ h => absurd h (Nat.not_lt_zero _)⟩, Touched.refl _ _ _,
      by have := ht2.1; omega, by have := ht2.2.1; omega⟩
  obtain ⟨hH3, ht3, -, -⟩ := hc3
  have ht2' : Touched Sp' C' mem1 mem2 := ht2.widen (by omega) (by omega)
  have ht3' : Touched Sp' C' mem2 mem3 := ht3.widen (by omega) (by omega)
  have hQt : ∀ {m m' : Mem}, Touched Sp' C' m m' → ∀ j, Q ≤ j → j < Q + 5800 →
      m'.bytes[j]! = m.bytes[j]! ∧ m'.written[j]! = m.written[j]! := fun ht j h1 h2 => ht.2.2.2.2.2 j (by omega)
  have hFt : ∀ {m m' : Mem}, Touched Sp' C' m m' → Fr m → Fr m' := fun ht hm =>
    Supported.tabs hFr hm (Nat.le_of_eq ht.1.symm) (hQt ht)
  have hpin : (Sp', C') ∈ blks Sp' C' Q := by simp [blks]
  have hO3 := OutG.touched hpre (OutG.touched hpre hO1 ht2' hpin (Nat.le_refl _) (Nat.le_refl _) (hFt ht2'))
    ht3' hpin (Nat.le_refl _) (Nat.le_refl _) (hFt ht3')
  rw [Nat.add_zero] at hH2
  refine ⟨Sp', C', kc', mem1, mem2, mem3, e1, hsl ▸ e2, e3, hS1, hnC, by rcases hnz with h | h <;> omega, hO3,
    Holds.append (Holds.touched ht3 (by omega) hH2) hH3, hap, hp32, ⟨bs1, bins1, fr1, hh1⟩, ?_, ?_,
    fun j h1 h2 => ?_⟩
  · rw [ht3.2.2.2.2.1, ht2.2.2.2.2.1, hc1]
  · rw [ht3.1, ht2.1]; exact hsz1
  · rw [(hQt ht3' j h1 h2).1, (hQt ht3' j h1 h2).2, (hQt ht2' j h1 h2).1, (hQt ht2' j h1 h2).2]
    exact hQ1 j h1 h2

/-- `data`'s bytes from `c`, followed by `piece`, are all of `data ++ piece`
from `c`. -/
theorem extract_tail_append (data piece : ByteArray) (c : Nat) (hc : c ≤ data.size) :
    (data ++ piece).extract c (data ++ piece).size = data.extract c data.size ++ piece := by
  rw [ByteArray.extract_append, ByteArray.size_append, show c - data.size = 0 by omega,
    show data.size + piece.size - data.size = piece.size by omega]
  have : data.extract c (data.size + piece.size) = data.extract c data.size := by
    apply ByteArray.ext
    simp only [ByteArray.data_extract]
    refine Array.extract_eq_extract_right.mpr ?_
    have : data.data.size = data.size := rfl
    omega
  simp [this]

/-- A stream of format `fmt` between two pieces of input: stopped in its body
on `data` from `a`, with the bytes from `c`, where the stop's buffer starts,
kept unread, `out` written within `max`, the output beside a staging array of
a stream no call of which stages more than `T` bytes, and the spec's run on
`data` alone short of its end. The stream has staged bytes, or it is a raw
stream fed none, between blocks with no bits held. -/
def Paused (fmt : «core:deflate/Format») (data : ByteArray) (c Q : Nat) (o : Output) (base s mx w T : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (z : IS)
    (mem : Mem) : Prop :=
  ∃ a bytes, a ≤ c ∧ c ≤ data.size ∧ z.state.next = Int32.ofNat (c - a) ∧
    HoldsBytes z.unread.repr z.unread.used (data.extract c data.size) ∧ z.format = fmt ∧
    z.part = .Body ∧ z.output = outWith o bytes (s + out.size) ∧ z.checksum = chkOf z.format X ∧ z.total = t ∧
    s + out.size ≤ mx ∧ Stop data a w run0 Q z.state z.block z.last_block out mem ∧
    data.size - c ≤ unreadBits / 8 ∧
    OutS base T Q z.staging s pre E bytes out mem ∧ (∀ st, run0 .empty ≠ .ok () st) ∧
    (Staged z ∨ data = .empty ∧ z.format = .Raw ∧ z.block = .None ∧ z.state.hold = 0 ∧ z.state.bits = 0)

/-- A zlib stream or a gzip member between two pieces of input, its blocks
ended where the spec's run ends on any more input, and its trailer due at byte
`c` of `data`, short of all its bytes: the bytes from `c` kept unread, `out`
written within `max`, the output beside the staging array as `Paused` has
it, and bytes staged. -/
def PausedT (fmt : «core:deflate/Format») (data : ByteArray) (c Q : Nat) (o : Output) (base s mx T : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (z : IS)
    (mem : Mem) : Prop :=
  ∃ pos bytes, (pos + 7) / 8 = c ∧ (∀ more, run0 more = .ok () ⟨pos, out⟩) ∧ c ≤ data.size ∧
    data.size < c + trLen fmt ∧ HoldsBytes z.unread.repr z.unread.used (data.extract c data.size) ∧ fmt ≠ .Raw ∧
    z.format = fmt ∧ z.part = .Trailer ∧ z.output = outWith o bytes (s + out.size) ∧ z.checksum = chkOf z.format X ∧
    z.total = t ∧ s + out.size ≤ mx ∧ z.state.codes = codesAt Q ∧ z.state.«$moved» = false ∧
    OutS base T Q z.staging s pre E bytes out mem ∧ Staged z

/-- A zlib stream between two pieces of input, short of its header's two bytes:
those it has kept unread, no output yet, the window it allows `W`, the
output beside the staging array as `Paused` has it, and bytes staged unless it
has been fed none. -/
def PausedH (data : ByteArray) (Q : Nat) (o : Output) (base T W : Nat) (E : List (Nat × Nat)) (z : IS)
    (mem : Mem) : Prop :=
  ∃ bytes, data.size < 2 ∧ HoldsBytes z.unread.repr z.unread.used data ∧ z.format = .Zlib ∧ z.part = .Header ∧
    z.window = Int32.ofNat W ∧ W ≤ 32768 ∧ z.output = outWith o bytes 0 ∧ z.checksum = chkOf .Zlib .empty ∧
    z.total = 0 ∧ z.block = .None ∧ Base z.state data 0 Q ∧ z.state.hold = 0 ∧ z.state.bits = 0 ∧
    z.state.fixed = false ∧ OutS base T Q z.staging 0 .empty E bytes .empty mem ∧ (Staged z ∨ data = .empty)

/-- A streaming decoder fails with `e` only where the run `R` allows it, and
never for want of input: it pauses there instead. -/
def Fails (R : Zlib.Result Unit) (s mx : Nat) (e : «core:deflate/DeflateError») : Prop :=
  e ≠ .TruncatedDeflateData ∧ ErrOk R s mx e

/-- A failure under a bound the run's output stays within is one the bound
plays no part in, so it is a failure under any bound. -/
theorem Fails.rebound {R : Zlib.Result Unit} {s m m' : Nat} {e : «core:deflate/DeflateError»}
    (h : Fails R s m e) (hm : s + R.state.out.size ≤ m) : Fails R s m' e := by
  obtain ⟨hne, h⟩ := h
  refine ⟨hne, ?_⟩
  cases R with
  | ok a st => exact absurd h.1 (by simp only [Result.state] at hm; omega)
  | error err st =>
    intro ht
    rcases h ht with h | ⟨h1, -⟩
    · exact .inl h
    · simp only [Result.state] at hm; omega

/-- How a stream of format `fmt` whose blocks ended at byte `q` of `D`, with `X`
all it wrote and `t` its size, ends on `D`: a raw stream there, and any other
past its trailer where the trailer is whole and checks; or paused in its
trailer where `D` ends first, the spec's run `run1` ending as it did on any
more input. `m` is what the call returns: the bytes taken of `D` past its first
`d`, as counted from the buffer's start `c`, or all `n` past them where it
pauses. -/
def Tail (fmt : «core:deflate/Format») (D : ByteArray) (q c d n Q : Nat) (o : Output) (base s mx T : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run1 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (m : Int32)
    (z : IS) (mem : Mem) : Prop :=
  (fmt = .Raw ∧ z.part = .End ∧ m = Int32.ofNat (q - c) - Int32.ofNat (d - c)) ∨
    (fmt ≠ .Raw ∧ q + trLen fmt ≤ D.size ∧ trRes fmt D q (chkOf fmt X) t = .Ok ∧ z.part = .End ∧
      m = Int32.ofNat (q + trLen fmt - c) - Int32.ofNat (d - c)) ∨
    (m = Int32.ofNat n ∧ PausedT fmt D q Q o base s mx T pre E run1 X t out z mem)

/-- A stream's blocks ended at byte `q` of `D`, with `X` all it wrote and `t`
its size, and its trailer there is whole and does not check. -/
def Mismatch (fmt : «core:deflate/Format») (D : ByteArray) (q : Nat) (X : ByteArray) (t : UInt32)
    (e : «core:deflate/DeflateError») : Prop :=
  fmt ≠ .Raw ∧ q + trLen fmt ≤ D.size ∧ trRes fmt D q (chkOf fmt X) t = .Err e

/-- A stream of format `fmt`, on `D` with `out` written, `X` all it wrote and
`t` its size, fails with `e` only where the spec's run `R` fails as `Fails`
allows, or ends its blocks before a trailer that does not check. -/
def Bad (fmt : «core:deflate/Format») (D : ByteArray) (R : Zlib.Result Unit) (s mx : Nat) (out X : ByteArray)
    (t : UInt32) (e : «core:deflate/DeflateError») : Prop :=
  Fails R s mx e ∨ ∃ pos y, R = .ok () ⟨pos, out ++ y⟩ ∧ s + (out ++ y).size ≤ mx ∧
    Mismatch fmt D ((pos + 7) / 8) (X ++ y) (t + UInt32.ofNat y.size) e

/-- What a stream that has written `y` more fails on, it fails on from before. -/
theorem Bad.cat {fmt : «core:deflate/Format»} {D : ByteArray} {R : Zlib.Result Unit} {s mx : Nat}
    {out X y : ByteArray} {t : UInt32} {e : «core:deflate/DeflateError»}
    (h : Bad fmt D R s mx (out ++ y) (X ++ y) (t + UInt32.ofNat y.size) e) : Bad fmt D R s mx out X t e := by
  rcases h with h | ⟨pos, y', hR, hs, hM⟩
  · exact .inl h
  · rw [ByteArray.append_assoc] at hR hs hM
    refine .inr ⟨pos, y ++ y', hR, hs, ?_⟩
    rw [ByteArray.size_append, UInt32.ofNat_add, ← UInt32.add_assoc]
    exact hM

/-- A stream of format `fmt` past its end, its blocks ended at byte `q` of `D`
with `X` all it wrote and `t` its size: a raw stream there, and any other past
a trailer there that checks. -/
def Done (fmt : «core:deflate/Format») (D : ByteArray) (q : Nat) (X : ByteArray) (t : UInt32) (z : IS) : Prop :=
  z.part = .End ∧ (fmt = .Raw ∨ fmt ≠ .Raw ∧ q + trLen fmt ≤ D.size ∧ trRes fmt D q (chkOf fmt X) t = .Ok)

/-- How `decode_piece` leaves a stream `Live` on `data` from `c`, given
`piece`: paused again on `data ++ piece`, with the run going on through it, or
with the spec's blocks ended there as `Tail` says, or failed as `Bad` allows,
the output beside the staging array of a stream no call of which stages more
than `T` bytes. -/
def PieceOut (fmt : «core:deflate/Format») (data piece : ByteArray) (c Q : Nat) (o : Output) (base s mx w T : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) :
    RI × IS → Mem → Prop
  | (.Ok m, z'), mem => (m = Int32.ofNat piece.size ∧ ∃ c' y, Paused fmt (data ++ piece) c' Q o base s mx w T pre E
        (fun more => run0 (piece ++ more)) (X ++ y) (t + UInt32.ofNat y.size) (out ++ y) z' mem) ∨
      ∃ pos y bytes, run0 piece = .ok () ⟨pos, out ++ y⟩ ∧ s + (out ++ y).size ≤ mx ∧
        z'.output = outWith o bytes (s + (out ++ y).size) ∧ OutS base T Q z'.staging s pre E bytes (out ++ y) mem ∧
        Tail fmt (data ++ piece) ((pos + 7) / 8) c data.size piece.size Q o base s mx T pre E
          (fun more => run0 (piece ++ more)) (X ++ y) (t + UInt32.ofNat y.size) (out ++ y) m z' mem
  | (.Err e, z'), mem => Bad fmt (data ++ piece) (run0 piece) s mx out X t e ∧ z'.failed = true ∧ ∃ bytes y,
      z'.output = outWith o bytes (s + (out ++ y).size) ∧ OutS base T Q z'.staging s pre E bytes (out ++ y) mem

/-- The frame `decode_parts` runs in on the staging block of `C` bytes at `Sp`
that `decode_piece` fills with `D`'s bytes from `c`. -/
theorem Loop.piece {D : ByteArray} {c Sp C Q : Nat} {o : Output} {base s mx Lc w F : Nat} {pre : ByteArray}
    (hnC : D.size - c ≤ C) (hp32 : Sp + C < 2 ^ 32) (hpQ : Sp ≠ Q) (oq : Outq o pre s mx w)
    (hmem : base + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32) (hFd : 2 * (D.size * 8 + 2 ^ 16) < F)
    (hFo : 2 ^ 31 < F) : Loop (stagedAt Sp C (D.size - c)) D c Sp C Q o base s mx Lc w F pre :=
  { hpi := rfl, hil := rfl, hdi := hnC, hPi := by omega, hPQ := hpQ, oq := oq, hmem := hmem,
    hF := Nat.lt_trans (by decide) hFo,
    hFd := Nat.lt_of_le_of_lt (Nat.le_mul_of_pos_left _ (by decide)) hFd,
    hFl := Nat.lt_of_le_of_lt (Nat.mul_le_mul_left 2 (Nat.add_le_add_left (by decide) _)) hFd }

/-- What `decode_piece` does once `decode_parts` answers and the staging array
`stg`, holding the `kept` bytes it kept and the `len` of the piece, is back in
the stream. -/
def pieceTail (stg : Lin) (kept len : Nat) (a : RU × IS) : Wado.M (RI × IS) :=
  match a.1 with
  | .Ok => do
    let l ← «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<u8>>::from» #[]
    pure (.Ok (a.2.state.next - Int32.ofNat kept), { a.2 with unread := l, staging := stg })
  | .Err .TruncatedDeflateData => do
    let l ← «core:linear/core:linear/LinearArray<u8>::to_list_of<u8>» stg a.2.state.next a.2.state.end
    pure (.Ok (Int32.ofNat len), { a.2 with unread := l, staging := stg })
  | .Err e => pure (.Err e, { a.2 with failed := true, staging := stg })

theorem OutG.heap {base s : Nat} {pre : ByteArray} {S E : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (h : OutG base s pre S E Fr bytes out mem) : ∃ bs bins fr, Heap bs bins fr mem := by
  obtain ⟨_, _, _, -, -, -, -, -, -, -, ⟨-, -, -, -, -, -, -, -, bs, bins, fr, -, hh, -⟩, -⟩ := h
  exact ⟨bs, bins, fr, hh⟩

/-- The staging array `decode_piece` fills, back in the stream, holds the
output beside it as `OutS` does. -/
theorem OutS.of_staged {base T Q Sp C kc s n : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : Arr} {out : ByteArray} {mem : Mem} (hS : Staging T (stagedAt Sp C n) Sp C kc) (hC : 0 < C)
    (hSQ : Sp ≠ Q) (h : OutG (base + 2 * C + 32 * kc) s pre (blks Sp C Q) E Fr bytes out mem) :
    OutS base T Q (stagedAt Sp C n) s pre E bytes out mem :=
  ⟨Sp, C, kc, hS, .inr hSQ, by
    rw [show held Q Sp C = blks Sp C Q by simp [held]; omega]; exact OutG.imp h fun _ => trivial⟩

theorem BodyFrom.staging {data : ByteArray} {a Pi mi Q : Nat} {z : IS} {o : Output} {base s mx w : Nat}
    {pre : ByteArray} {E : List (Nat × Nat)} {R : Zlib.Result Unit} {run0 : Run} {out0 X : ByteArray} {t : UInt32}
    {r : RU × IS} {mem : Mem} (h : BodyFrom data a Pi mi Q z o base s mx w pre E R run0 out0 X t r mem) :
    r.2.staging = z.staging ∧ ∃ bs bins fr, Heap bs bins fr mem := by
  obtain ⟨_ | e, z'⟩ := r
  · obtain ⟨_, _, _, _, _, -, -, -, -, -, -, rfl, hO⟩ := h
    obtain ⟨_, _, _, -, -, -, -, -, -, -, ⟨-, -, -, -, -, -, -, -, bs, bins, fr, -, hh, -⟩, -⟩ := hO
    exact ⟨rfl, bs, bins, fr, hh⟩
  · obtain ⟨-, _, _, _, _, _, _, rfl, -, -, -, hO, -⟩ := h
    obtain ⟨_, _, _, -, -, -, -, -, -, -, ⟨-, -, -, -, -, -, -, -, bs, bins, fr, -, hh, -⟩, -⟩ := hO
    exact ⟨rfl, bs, bins, fr, hh⟩

theorem TrailerRes.staging {D : ByteArray} {q : Nat} {z : IS} {r : RU × IS} (h : TrailerRes D q z r) :
    r.2.staging = z.staging := by
  obtain ⟨_ | e, z'⟩ := r
  · obtain ⟨-, -, rfl⟩ := h; rfl
  · rcases h with ⟨-, -, rfl⟩ | ⟨-, -, rfl⟩ <;> rfl

theorem PartsFrom.staging {fmt : «core:deflate/Format»} {D : ByteArray} {B : RU × IS → Mem → Prop}
    {r : RU × IS} {mem : Mem} {S : Lin} (hB : ∀ r mem, B r mem → r.2.staging = S ∧ ∃ bs bins fr, Heap bs bins fr mem)
    (h : PartsFrom fmt D B r mem) : r.2.staging = S ∧ ∃ bs bins fr, Heap bs bins fr mem := by
  rcases h with ⟨-, h⟩ | ⟨z', h, ⟨-, rfl⟩ | ⟨-, q, -, -, hT⟩⟩
  · exact hB r mem h
  · exact ⟨(hB _ mem h).1, (hB _ mem h).2⟩
  · exact ⟨(TrailerRes.staging hT).trans (hB _ mem h).1, (hB _ mem h).2⟩

/-- Once `decode_parts` decodes the block of `data`'s bytes from `c` and
`piece` as a stream `z` resumed in its body, `decode_piece` leaves it as
`PieceOut` says. -/
theorem piece_tail {fmt : «core:deflate/Format»} {data piece : ByteArray} {c Sp C kc Q : Nat} {o : Output}
    {base s mx w T F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} (z : IS) (hfz : z.format = fmt) (hpart : z.part = .Body) (hcd : c ≤ data.size)
    (hn : (data ++ piece).size - c < 2 ^ 30) (hS : Staging T (stagedAt Sp C ((data ++ piece).size - c)) Sp C kc)
    (hC : 0 < C) (hSQ : Sp ≠ Q) (hFo : 2 ^ 31 < F)
    (hends : ∀ x s', run0 x = .ok () s' → ∀ y, run0 (x ++ y) = .ok () s') (a : RU × IS) :
    Reaches F (pieceTail (stagedAt Sp C ((data ++ piece).size - c)) (data.size - c) piece.size a)
      (PartsFrom fmt ((data ++ piece).extract c (data ++ piece).size)
        (BodyFrom (data ++ piece) c Sp C Q z o (base + 2 * C + 32 * kc) s mx w pre E (run0 piece)
          (fun more => run0 (piece ++ more)) out X t) a)
      (PieceOut fmt data piece c Q o base s mx w T pre E run0 X t out) := by
  have hDs : ((data ++ piece).extract c (data ++ piece).size).size = (data ++ piece).size - c := by simp
  obtain ⟨r, z'⟩ := a
  rintro mem4 (⟨hne, hD⟩ | ⟨z'', hD, hT⟩)
  rotate_left
  · obtain ⟨st2, pos2, b2, bytes2, y, hR2, hs2, hB2, hf2, hlo2, hb2, rfl, hO4⟩ := hD
    have hO5 := OutS.of_staged hS hC hSQ hO4
    have hq2 : c ≤ (pos2 + 7) / 8 := by omega
    have hqs : (pos2 + 7) / 8 ≤ (data ++ piece).size := by obtain ⟨-, -, h2, -⟩ := hf2; omega
    have hq8 : ((pos2 + 7) / 8 * 8 + 0) / 8 = (pos2 + 7) / 8 := by omega
    have hnx : (seekIn st2 (data ++ piece) c ((pos2 + 7) / 8 * 8) 0).next = Int32.ofNat ((pos2 + 7) / 8 - c) := by
      simp only [seekIn, hq8]
    have hDq := trRes_extract fmt (data ++ piece) (e := (data ++ piece).size) hq2
    rcases hT with ⟨hraw, hr⟩ | ⟨hzl, q, hn', hq, hT⟩
    · simp only [Prod.mk.injEq] at hr
      obtain ⟨rfl, rfl⟩ := hr
      simp only [pieceTail, Builtin.array_len, pure_bind,
        «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<u8>>::from»]
      refine ⟨_, _, rfl, Or.inr ⟨pos2, y, bytes2, hR2, hs2, rfl, hO5, .inl ⟨hraw, rfl, ?_⟩⟩⟩
      simp only [withB, hnx]
    · have hqq : q = (pos2 + 7) / 8 - c := by
        refine i32_ofNat_inj (hn'.symm.trans hnx) (by omega) (by omega)
      subst hqq
      have hse : (seekIn st2 (data ++ piece) c ((pos2 + 7) / 8 * 8) 0).«end» =
          Int32.ofNat ((data ++ piece).size - c) := hB2.he
      rcases r with _ | e
      · obtain ⟨hq4, hck2, rfl⟩ := hT
        simp only [withB, hfz] at hq4 hck2
        rw [hDs] at hq4
        rw [hDq (by omega) (Nat.le_refl _)] at hck2
        simp only [pieceTail, Builtin.array_len, pure_bind,
          «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<u8>>::from»]
        refine ⟨_, _, rfl, Or.inr ⟨pos2, y, bytes2, hR2, hs2, rfl, hO5,
          .inr (.inl ⟨hzl, by omega, hck2, rfl, ?_⟩)⟩⟩
        simp only [skip, withB, hnx, hfz, i32_add]
        rw [show (pos2 + 7) / 8 - c + trLen fmt = (pos2 + 7) / 8 + trLen fmt - c by omega]
      · rcases hT with ⟨hq4, hck2, rfl⟩ | ⟨hsh, rfl, rfl⟩
        · simp only [withB, hfz] at hq4 hck2
          rw [hDs] at hq4
          rw [hDq (by omega) (Nat.le_refl _)] at hck2
          cases e <;> first
            | exact absurd hck2 (trRes_ne _ _ _ _ _)
            | (simp only [pieceTail, skip, withB]
               exact ⟨_, _, rfl, .inr ⟨pos2, y, hR2, hs2, hzl, by omega, hck2⟩, rfl, bytes2, y, rfl, hO5⟩)
        · have hP4 : Piece (data ++ piece) c Sp mem4 := by
            obtain ⟨_, _, _, _, _, _, _, _, _, _, ⟨_, _, _, h, _⟩, _⟩ := hO4
            exact h.1
          have hRet := to_list_of_returns (input := stagedAt Sp C ((data ++ piece).size - c)) (Pi := Sp)
            (data := (data ++ piece).extract c (data ++ piece).size) (F := F) rfl (by rw [hDs]) (Nat.le_refl _)
            (by omega) (a := (pos2 + 7) / 8 - c) (b := (data ++ piece).size - c) (by omega) (by omega)
            (by omega) (by omega)
          simp only [pieceTail, withB, hnx, hse]
          rw [bind_ok _ _ _ _ _ _ (hRet mem4 hP4)]
          have hex : ((data ++ piece).extract c (data ++ piece).size).extract ((pos2 + 7) / 8 - c)
              ((data ++ piece).size - c) = (data ++ piece).extract ((pos2 + 7) / 8) (data ++ piece).size := by
            rw [ByteArray.extract_extract]
            congr 1 <;> omega
          have hHB : HoldsBytes (((data ++ piece).extract c (data ++ piece).size).extract ((pos2 + 7) / 8 - c)
              ((data ++ piece).size - c)).data (Int32.ofNat ((data ++ piece).size - c - ((pos2 + 7) / 8 - c)))
              ((data ++ piece).extract ((pos2 + 7) / 8) (data ++ piece).size) := by
            rw [hex, show (data ++ piece).size - c - ((pos2 + 7) / 8 - c) =
              ((data ++ piece).extract ((pos2 + 7) / 8) (data ++ piece).size).size by simp; omega]
            exact holds_self _
          exact ⟨_, _, rfl, Or.inr ⟨pos2, y, bytes2, hR2, hs2, rfl, hO5, .inr (.inr ⟨rfl, pos2, bytes2, rfl,
            fun more => hends _ _ hR2 more, hqs, by simp only [withB, hfz] at hsh; rw [hDs] at hsh; omega, hHB,
            hzl, hfz, rfl, rfl, rfl, rfl, hs2, hB2.hc, hB2.hm, hO5, hS.staged hC⟩)⟩⟩
  · rcases r with _ | e
    · exact absurd rfl hne
    obtain ⟨hE, st2, o', blk, lb, bytes2, y, rfl, -, -, rfl, hO4, hT4⟩ := hD
    have hP4 : Piece (data ++ piece) c Sp mem4 := by
      obtain ⟨_, _, _, _, _, _, _, _, _, _, ⟨_, _, _, h, _⟩, _⟩ := hO4
      exact h
    have hO5 := OutS.of_staged hS hC hSQ hO4
    by_cases he : e = .TruncatedDeflateData
    · subst he
      obtain ⟨hS4, hs4, hN4⟩ := hT4 rfl
      have hS5 := hS4
      obtain ⟨pos3, b3, k3, hseek3, hB3, -, hf3, hlo3, -, -, -⟩ := hS4
      have hnx : st2.next = Int32.ofNat ((pos3 + b3) / 8 - c) := by rw [hseek3]; rfl
      have hf31 := hf3.2.2.1
      have hRet := to_list_of_returns (input := stagedAt Sp C ((data ++ piece).size - c)) (Pi := Sp)
        (data := (data ++ piece).extract c (data ++ piece).size) (F := F) rfl (by rw [hDs]) (Nat.le_refl _)
        (by omega) (a := (pos3 + b3) / 8 - c) (b := (data ++ piece).size - c) (by omega) (by omega) (by omega)
        (by omega)
      simp only [pieceTail, withB, hnx, hB3.he]
      rw [bind_ok _ _ _ _ _ _ (hRet mem4 hP4)]
      have hex : ((data ++ piece).extract c (data ++ piece).size).extract ((pos3 + b3) / 8 - c)
          ((data ++ piece).size - c) = (data ++ piece).extract ((pos3 + b3) / 8) (data ++ piece).size := by
        rw [ByteArray.extract_extract]
        congr 1 <;> omega
      have hHB : HoldsBytes (((data ++ piece).extract c (data ++ piece).size).extract ((pos3 + b3) / 8 - c)
          ((data ++ piece).size - c)).data (Int32.ofNat ((data ++ piece).size - c - ((pos3 + b3) / 8 - c)))
          ((data ++ piece).extract ((pos3 + b3) / 8) (data ++ piece).size) := by
        rw [hex, show (data ++ piece).size - c - ((pos3 + b3) / 8 - c) =
          ((data ++ piece).extract ((pos3 + b3) / 8) (data ++ piece).size).size by simp; omega]
        exact holds_self _
      refine ⟨_, _, rfl, Or.inl ⟨rfl, (pos3 + b3) / 8, y, c, bytes2, by omega, by omega, hnx, hHB, hfz, hpart, rfl,
        rfl, rfl, hs4, hS5, hN4.unread hnx (by omega) (by omega), hO5, fun st h => ?_, .inl (hS.staged hC)⟩⟩
      simp only [ByteArray.append_empty] at h
      rw [h] at hE
      cases hE.2
    · cases e <;> first
        | exact absurd rfl he
        | (simp only [pieceTail, withB]
           exact ⟨_, _, rfl, .inl ⟨he, hE⟩, rfl, bytes2, y, rfl, hO5⟩)

/-- The stream `decode_piece` hands `decode_parts`, `n` bytes staged. -/
abbrev handed (z : IS) (n : Nat) : IS :=
  { z with staging := linAt 0 0, state := { z.state with next := 0, «end» := Int32.ofNat n } }

/-- `decode_piece` stages what the stream kept and the slice's bytes from `at`
in its staging array, as `piece_fill` does, runs `decode_parts` on them, and
ends as `pieceTail` says once the array is back in the stream. -/
theorem decode_piece_runs {z : IS} {u piece : ByteArray} {n L Sp' C' F : Nat} {mem mem1 mem2 mem3 : Mem}
    {M : RU × IS → Mem → Prop} {Post : RI × IS → Mem → Prop} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hu : z.unread.used = Int32.ofNat u.size) (hn : u.size + piece.size = n) (hl : z.staging.len = Int32.ofNat L)
    (hL : L < 2 ^ 31)
    (e1 : «core:linear/core:linear/LinearArray<u8>::lengthen» { z.staging with len := Int32.ofNat 0 }
      (Int32.ofNat n) mem F = .ok (((), stagedAt Sp' C' n), mem1))
    (hh1 : ∃ bs bins fr, Heap bs bins fr mem1)
    (e2 : «core:linear/core:linear/LinearArray<u8>::write_bytes» (stagedAt Sp' C' n) (Int32.ofNat 0)
      (byteSlice z.unread) (Int32.ofNat 0) (Int32.ofNat u.size) mem1 F = .ok (((), stagedAt Sp' C' n), mem2))
    (e3 : «core:linear/core:linear/LinearArray<u8>::write_bytes» (stagedAt Sp' C' n) (Int32.ofNat u.size)
      { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size)
      mem2 F = .ok (((), stagedAt Sp' C' n), mem3))
    (hparts : Reaches F («core:deflate/core:deflate/InflateStream::decode_parts»
      (handed z n) (stagedAt Sp' C' n)) (· = mem3) M)
    (hM : ∀ a mem, M a mem → a.2.staging = linAt 0 0 ∧ ∃ bs bins fr, Heap bs bins fr mem)
    (htail : ∀ a, Reaches F (pieceTail (stagedAt Sp' C' n) u.size piece.size a) (M a) Post) :
    ∃ a mem', «core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size)
        mem F = .ok (a, mem') ∧ Post a mem' := by
  obtain ⟨bs1, bins1, fr1, hh1⟩ := hh1
  simp only [«core:deflate/core:deflate/InflateStream::decode_piece»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, pure_bind, input_slice, i32_add,
    i32_lit]
  rw [bind_ok _ _ _ _ _ _ (truncate_ok _ L hl hL mem F), hn, bind_ok _ _ _ _ _ _ e1,
    bind_ok _ _ _ _ _ _ (show «core:linear/core:linear/LinearArray<u8>::filled» (Int32.ofNat 0) 0 mem1 F =
      .ok (linAt 0 0, mem1) from empty_ok mem1 F hh1),
    bind_ok _ _ _ _ _ _ e2, bind_ok _ _ _ _ _ _ e3]
  simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  refine Reaches.bind hparts ?_ mem3 rfl
  rintro ⟨r', z'⟩ mem4 hM4
  obtain ⟨hz0, bs4, bins4, fr4, hh4⟩ := hM _ _ hM4
  dsimp only at hz0
  simp only [hz0, Bool.false_eq_true, ↓reduceIte, Bool.not_false]
  rw [bind_ok _ _ _ _ _ _ (drop_null mem4 F hh4)]
  exact htail _ mem4 hM4

/-- The list `decode_piece` keeps of no bytes. -/
def emptyList : «core:prelude/list.wado/List<u8>» := ⟨(ByteArray.empty.extract 0 0).data, Int32.ofNat (0 - 0)⟩

/-- `decode_piece` on no bytes, from a stream that kept none and has no
staging block, pauses where `decode_parts` pauses on no input, the memory as
it was. -/
theorem decode_piece_empty {z zz : IS} {F : Nat} {mem : Mem} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hu : z.unread.used = Int32.ofNat 0) (hstg : z.staging = stagedAt 0 0 0) (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30)
    (hs : «at» ≤ b0 - a0) (hr : b0 ≤ r.size) (hh : ∃ bs bins fr, Heap bs bins fr mem) (hF : 2 ^ 30 < F)
    (hparts : Reaches F («core:deflate/core:deflate/InflateStream::decode_parts»
      (handed z 0) (stagedAt 0 0 0)) (· = mem) (fun a m => m = mem ∧ a = (.Err .TruncatedDeflateData, zz)))
    (hzs : zz.staging = linAt 0 0) (hzn : zz.state.next = Int32.ofNat 0) (hze : zz.state.«end» = Int32.ofNat 0) :
    «core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat 0) mem F =
      .ok ((.Ok (Int32.ofNat 0), { zz with unread := emptyList, staging := stagedAt 0 0 0 }), mem) := by
  obtain ⟨bs, bins, fr, hH⟩ := hh
  have hnone : ∀ (m0 : Mem), TranslatedInflateCopy.Copied (0 + 0) .empty 0 ByteArray.empty.size m0 m0 := fun m0 =>
    ⟨⟨by simp, by simp, fun _ _ h => absurd h (by simp)⟩, Touched.refl _ _ _, by simp, by simp⟩
  obtain ⟨mem2, e2, hc2⟩ := write_bytes_runs (stagedAt 0 0 0) 0 0 rfl rfl z.unread.repr 0 0 0 0 .empty F mem
    (fun _ h => absurd h (by simp)) (Nat.le_refl _) (by decide) (by simp) (Nat.zero_le _) (by simp) (by decide)
    (by simp) (by simp; omega) mem (hnone mem)
  have hm2 : mem2 = mem := hc2.2.1.zero
  subst hm2
  obtain ⟨mem3, e3, hc3⟩ := write_bytes_runs (stagedAt 0 0 0) 0 0 rfl rfl r a0 b0 0 «at» .empty F mem2
    (fun _ h => absurd h (by simp)) hab hb0 (by simpa using hs) hr (by simp) (by decide) (by simp) (by simp; omega)
    mem2 (hnone mem2)
  have hm3 : mem3 = mem2 := hc3.2.1.zero
  subst hm3
  have hsl : byteSlice z.unread = { repr := z.unread.repr, start := Int32.ofNat 0, «end» := Int32.ofNat 0 } := by
    simp only [byteSlice, hu]; rfl
  have htail : ∀ a, Reaches F (pieceTail (stagedAt 0 0 0) ByteArray.empty.size ByteArray.empty.size a)
      (fun m => m = mem3 ∧ a = (.Err .TruncatedDeflateData, zz))
      (fun a m => m = mem3 ∧ a = (.Ok (Int32.ofNat 0), { zz with unread := emptyList, staging := stagedAt 0 0 0 })) := by
    rintro a m ⟨rfl, rfl⟩
    have hRet := to_list_of_returns (input := stagedAt 0 0 0) (Pi := 0) (data := .empty) (F := F) rfl rfl
      (Nat.le_refl _) (by decide) (a := 0) (b := 0) (Nat.le_refl _) (Nat.le_refl _) (by decide) (by simp; omega)
    simp only [pieceTail, hzn, hze]
    rw [bind_ok _ _ _ _ _ _ (hRet m (Holds.empty (Nat.zero_le _) (by decide)))]
    exact ⟨_, _, rfl, rfl, rfl⟩
  obtain ⟨a, mem', e, hm', ha⟩ := decode_piece_runs (u := .empty) (piece := .empty) (n := 0) (L := 0)
    (Sp' := 0) (C' := 0) (mem1 := mem3) (mem2 := mem3) (mem3 := mem3)
    (M := fun a m => m = mem3 ∧ a = (.Err .TruncatedDeflateData, zz))
    (Post := fun a m => m = mem3 ∧ a = (.Ok (Int32.ofNat 0), { zz with unread := emptyList, staging := stagedAt 0 0 0 }))
    r a0 b0 «at» hu rfl (by rw [hstg]) (by decide)
    (by rw [hstg]; exact lengthen_fits mem3 F _ 0 0 0 0 rfl rfl (Nat.le_refl _) (Nat.le_refl _) (by decide)) ⟨bs, bins, fr, hH⟩
    (by rw [hsl]; exact e2) e3 (fun m h => hparts m h)
    (fun _ _ h => by rw [h.2]; exact ⟨hzs, h.1 ▸ ⟨bs, bins, fr, hH⟩⟩) htail
  rw [hm', ha] at e
  exact e

/-- `decode_piece` on a stream `Paused` in its body decodes `piece`, the
slice's bytes from `at`, as the spec goes on through it. -/
theorem decode_piece_body {fmt : «core:deflate/Format»} {data piece : ByteArray} {c Q : Nat} {o : Output}
    {base s mx Lc w T T' F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray}
    {t : UInt32} {out : ByteArray} {z : IS} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!)
    (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30) (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size)
    (hnz : 0 < (data ++ piece).size - c ∨ Staged z) (hn : (data ++ piece).size - c ≤ T') (hT : T ≤ T') (hT' : T' < 2 ^ 30)
    (hpre : pre.size ≤ s) (oq : Outq o pre s mx w)
    (hroom : 2 * (base + 4 * T' + 1024) + 8 * (s + out.size + 273) + 1024 < 2 ^ 32)
    (hmem : base + 4 * T' + 1024 + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ piece).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) (hc : CapOk (run0 piece) s Lc) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (Paused fmt data c Q o base s mx w T pre E run0 X t out z)
      (PieceOut fmt data piece c Q o base s mx w T' pre E run0 X t out) := by
  intro mem ⟨a, bytes, hac, hcd, hnext, hU, hfz, hpart, hout, hck, htot, hsmx, hStop, _, ⟨Sp, C, kc, hSt, hSQ, hO⟩, _⟩
  have hsz : (data ++ piece).size = data.size + piece.size := ByteArray.size_append
  have husz : (data.extract c data.size).size = data.size - c := by simp
  have hnn : (data.extract c data.size).size + piece.size = (data ++ piece).size - c := by omega
  obtain ⟨Sp', C', kc', mem1, mem2, mem3, e1, e2, e3, hS1, hnC, hC', hO3, hH3, hap, hp32, hh1, hc3, hsz3, hQ3⟩ :=
    piece_fill F hpre hSt hSQ hO (fun _ _ _ _ _ => trivial) z.unread (data.extract c data.size) piece hU r a0 b0
      «at» hd hab hb0 hs hr (by rw [hnn]; exact hnz.imp id hSt.ne) (by rw [hnn]; exact hn) hT hT' (Nat.lt_trans (by decide) hFo) hroom
  obtain ⟨L, hstg, hLC, hC2, -, -, -⟩ := hSt
  rw [hnn] at e1 e2 e3 hS1 hnC
  rw [← extract_tail_append data piece c hcd] at hH3
  have hS3 := Supported.tabs (Stop.supported (List.mem_singleton_self _))
    (Stop.reanchor piece c hStop hnext hac hcd (by omega)) hsz3 hQ3
  obtain ⟨pos, b, k, hseek, hB, hTb, hf, hlo, hb, hk, hrun⟩ := hS3
  have hR : k ⟨data ++ piece, w⟩ ⟨pos, out⟩ = run0 piece := by
    have := hrun .empty
    simp only [ByteArray.append_empty] at this
    exact this.symm
  have hkr : (fun more => k ⟨data ++ piece ++ more, w⟩ ⟨pos, out⟩) = fun more => run0 (piece ++ more) :=
    funext fun more => (hrun more).symm
  have hSQ' : Sp' ≠ Q := by omega
  have hkc := hS1.kc
  have hmem' : base + 2 * C' + 32 * kc' + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32 := by
    have h := stage_mem hkc hmem
    rwa [← Nat.add_assoc] at h
  have hparts := decode_parts_body_resumes (E := E) (Loop.piece hnC hp32 hSQ' oq hmem' hFd hFo) (run0 piece) hc
    { z with
      staging := linAt 0 0, state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } }
    X t hpart rfl hout hseek hB hf hlo hb hsmx hR hck htot hFo
  refine decode_piece_runs (u := data.extract c data.size) (n := (data ++ piece).size - c) r a0 b0 «at» hU.hu
    (by omega) (by rw [hstg]) (by omega) e1 hh1 e2 e3
    (fun mem h => by rw [h]; exact hparts mem3 ⟨OutG.imp hO3 fun _ => ⟨hH3, hTb⟩, hk⟩)
    (fun _ _ h => PartsFrom.staging (fun _ _ h => BodyFrom.staging h) h) fun a => ?_
  rw [hkr, husz]
  subst hfz
  exact piece_tail (z := { z with
      staging := linAt 0 0, state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } })
    rfl hpart hcd (by omega) hS1 hC' hSQ' hFo (fun x _ hx y => hStop.ends (x := x) hx y) a

/-- A byte array of no bytes is the empty one. -/
theorem empty_of_size {d : ByteArray} (h : d.size = 0) : d = .empty :=
  ByteArray.ext (Array.eq_empty_of_size_eq_zero h)

/-- The list `decode_piece` keeps of no bytes holds them. -/
theorem holds_emptyList : HoldsBytes emptyList.repr emptyList.used .empty := holds_self (ByteArray.empty.extract 0 0)

/-- Past the state it sets, a state whose `next` and `end` are 0 is the one
`decode_piece` hands `decode_parts` on no bytes. -/
theorem state_zero {st : St} (hn : st.next = Int32.ofNat 0) (he : st.«end» = Int32.ofNat 0) :
    { st with next := Int32.ofNat 0, «end» := Int32.ofNat 0 } = st := by
  cases st
  simp only at hn he
  rw [hn, he]

/-- `decode_piece` on no bytes, from a raw stream `Paused` before it staged
any, pauses as it was. -/
theorem decode_piece_fresh {fmt : «core:deflate/Format»} {data piece : ByteArray} {c Q : Nat} {o : Output}
    {base s mx w T T' F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray}
    {t : UInt32} {out : ByteArray} {z : IS} {mem : Mem} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30) (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size)
    (hp0 : piece.size = 0) (hT : T ≤ T') (hT' : T' < 2 ^ 30) (hFo : 2 ^ 31 < F)
    (hP : Paused fmt data c Q o base s mx w T pre E run0 X t out z mem) (hns : ¬ Staged z) :
    ∃ a mem', «core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size)
        mem F = .ok (a, mem') ∧ PieceOut fmt data piece c Q o base s mx w T' pre E run0 X t out a mem' := by
  obtain ⟨a, bytes, hac, hcd, hnext, hU, hfz, hpart, hout, hck, htot, hsmx, hStop, hub, ⟨Sp, C, kc, hSt, hSQ, hO⟩,
    hne, hfr⟩ := hP
  rcases hfr with hst | ⟨rfl, hraw, hblk, hh, hb⟩
  · exact absurd hst hns
  obtain rfl := empty_of_size hp0
  obtain ⟨rfl, rfl⟩ : c = 0 ∧ a = 0 := by simp at hcd; omega
  obtain ⟨hstg, rfl⟩ := hSt.unstaged hns
  have he : z.state.«end» = Int32.ofNat 0 := by obtain ⟨_, _, _, _, hB, -⟩ := hStop; exact hB.he
  have hst := state_zero hnext he
  have hu : z.unread.used = Int32.ofNat 0 := by have := hU.hu; simpa using this
  have e := decode_piece_empty (zz := startAt { z with staging := linAt 0 0 } 0 0) r a0 b0 «at» hu hstg hab hb0
    (by simpa using hs) hr (OutG.heap hO) (Nat.lt_trans (by decide) hFo)
    (decode_parts_body_empty (stagedAt 0 0 0) { z with staging := linAt 0 0 } rfl hraw hpart hblk hh hb he
      (Nat.lt_trans (by decide) hFo)) rfl rfl rfl
  refine ⟨_, _, e, .inl ⟨rfl, 0, .empty, ?_⟩⟩
  simp only [ByteArray.empty_append, ByteArray.append_empty, ByteArray.size_empty,
    show UInt32.ofNat 0 = 0 from rfl, UInt32.add_zero, startAt, hst]
  refine ⟨0, bytes, Nat.le_refl _, Nat.le_refl _, hnext, holds_emptyList, hfz, hpart, hout, hck, htot, hsmx, hStop,
    hub, ?_, hne, .inr ⟨rfl, hraw, hblk, hh, hb⟩⟩
  rw [← hstg]
  exact OutS.mono ⟨Sp, 0, kc, hSt, hSQ, hO⟩ (Nat.le_refl _) hT hT'

/-- `decode_piece` on no bytes, from a zlib stream or a gzip member before its
header that has staged none, pauses as it was. -/
theorem decode_piece_header_empty {z : IS} {F : Nat} {mem : Mem} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hu : z.unread.used = Int32.ofNat 0) (hstg : z.staging = stagedAt 0 0 0) (hfmt : z.format ≠ .Raw)
    (hpart : z.part = .Header) (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30) (hs : «at» ≤ b0 - a0) (hr : b0 ≤ r.size)
    (hh : ∃ bs bins fr, Heap bs bins fr mem) (hFo : 2 ^ 31 < F) :
    «core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat 0) mem F =
      .ok ((.Ok (Int32.ofNat 0), { handed z 0 with unread := emptyList, staging := stagedAt 0 0 0 }), mem) :=
  decode_piece_empty r a0 b0 «at» hu hstg hab hb0 hs hr hh (Nat.lt_trans (by decide) hFo)
    (decode_parts_header_short (input := stagedAt 0 0 0) (D := .empty) (handed z 0) hfmt hpart rfl rfl (by decide) (Nat.le_of_lt (Nat.lt_trans (by decide) hFo))) rfl rfl rfl

/-- How `decode_piece` leaves a zlib stream `PausedH` on `data`, given `piece`:
paused again where the two still fall short of the header; failed where they
start with a header the spec does not read; and past a header it reads, on
into the body as `PieceOut` says, from byte 0 under the window `hdrWin`. -/
def PieceOutH (data piece : ByteArray) (Q : Nat) (o : Output) (base mx W T : Nat) (E : List (Nat × Nat)) :
    RI × IS → Mem → Prop
  | (r, z'), mem =>
    ((data ++ piece).size < 2 ∧ r = .Ok (Int32.ofNat piece.size) ∧ PausedH (data ++ piece) Q o base T W E z' mem) ∨
    (2 ≤ (data ++ piece).size ∧ ¬ HdrOk (data ++ piece)[0]!.toNat (data ++ piece)[1]!.toNat ∧
      (∃ e, r = .Err e ∧ e ≠ .TruncatedDeflateData) ∧ z'.failed = true ∧ ∃ bytes, z'.output = outWith o bytes 0 ∧
        OutS base T Q z'.staging 0 .empty E bytes .empty mem) ∨
    (2 ≤ (data ++ piece).size ∧ HdrOk (data ++ piece)[0]!.toNat (data ++ piece)[1]!.toNat ∧
      PieceOut .Zlib data piece 0 Q (withWin o (Int32.ofNat (hdrWin (data ++ piece) W))) base 0 mx
        (hdrWin (data ++ piece) W) T .empty E
        (fun more => Zlib.Resume.rest ⟨data ++ more, hdrWin (data ++ piece) W⟩ ⟨16, .empty⟩) .empty 0 .empty (r, z')
        mem)

/-- `decode_piece` on a zlib stream `PausedH` reads its header from what it
kept and `piece`, the slice's bytes from `at`, as `PieceOutH` says. -/
theorem decode_piece_header {data piece : ByteArray} {Q : Nat} {o : Output} {base mx Lc W T T' F : Nat}
    {E : List (Nat × Nat)} {z : IS} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!) (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30)
    (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size) (hn : (data ++ piece).size ≤ T')
    (hT : T ≤ T') (hT' : T' < 2 ^ 30) (oq : Outq o .empty 0 mx W)
    (hroom : 2 * (base + 4 * T' + 1024) + 8 * 273 + 1024 < 2 ^ 32)
    (hmem : base + 4 * T' + 1024 + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ piece).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F)
    (hc : CapOk (Zlib.Resume.rest ⟨data ++ piece, hdrWin (data ++ piece) W⟩ ⟨16, .empty⟩) 0 Lc) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (PausedH data Q o base T W E z)
      (PieceOutH data piece Q o base mx W T' E) := by
  intro mem ⟨bytes, hds2, hU, hfz, hpart, hwin, hW, hout, hck, htot, hblk, hB, hho, hbits, hfx,
    ⟨Sp, C, kc, hSt, hSQ, hO⟩, hfr⟩
  by_cases hnz : 0 < (data ++ piece).size ∨ Staged z
  rotate_left
  · have hns : ¬ Staged z := fun h => hnz (.inr h)
    rcases hfr with h | rfl
    · exact absurd h hns
    have h0 : ¬ 0 < (ByteArray.empty ++ piece).size := fun h => hnz (.inl h)
    rw [ByteArray.size_append, ByteArray.size_empty] at h0
    obtain rfl := empty_of_size (show piece.size = 0 by omega)
    obtain ⟨hstg, rfl⟩ := hSt.unstaged hns
    have hu : z.unread.used = Int32.ofNat 0 := by have := hU.hu; simpa using this
    have e := decode_piece_header_empty r a0 b0 «at» hu hstg (by simp only [hfz]; nofun) hpart hab hb0
      (by simpa using hs) hr (OutG.heap hO) hFo
    refine ⟨_, _, e, .inl ⟨by simp, rfl, bytes, by simp, by simpa using holds_emptyList, hfz, hpart, hwin, hW, hout,
      hck, htot, hblk, ⟨hB.hc, hB.hm, by simp, ⟨hB.ha.hl, hB.ha.hw⟩⟩, hho, hbits, hfx, ?_, .inr (by simp)⟩⟩
    rw [← hstg]
    exact OutS.mono ⟨Sp, 0, kc, hSt, hSQ, hO⟩ (Nat.le_refl _) hT hT'
  have hsz : (data ++ piece).size = data.size + piece.size := ByteArray.size_append
  have hnn : data.size + piece.size = (data ++ piece).size - 0 := by omega
  obtain ⟨Sp', C', kc', mem1, mem2, mem3, e1, e2, e3, hS1, hnC, hC', hO3, hH3, hap, hp32, hh1, -, -, -⟩ :=
    piece_fill F (by simp) hSt hSQ hO (fun _ _ _ _ _ => trivial) z.unread data piece hU r a0 b0 «at» hd
      hab hb0 hs hr (by rw [hnn]; exact hnz.imp (fun h => by omega) hSt.ne) (by omega) hT hT' (Nat.lt_trans (by decide) hFo)
      (by simp only [ByteArray.size_empty, Nat.zero_add]; exact hroom)
  obtain ⟨L, hstg, hLC, hC2, -, -, -⟩ := hSt
  rw [hnn] at e1 e2 e3 hS1 hnC
  have hSQ' : Sp' ≠ Q := by omega
  have hmem' : base + 2 * C' + 32 * kc' + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32 := by
    have h := stage_mem hS1.kc hmem
    rwa [← Nat.add_assoc] at h
  have hB' : Base { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - 0) } (data ++ piece) 0 Q :=
    ⟨hB.hc, hB.hm, rfl, ⟨hB.ha.hl, hB.ha.hw⟩⟩
  have hH3' : Kept (data ++ piece) 0 Sp' Q
      { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - 0) } mem3 :=
    ⟨piece_zero.mpr hH3, fun hf => absurd (show z.state.fixed = true from hf) (by rw [hfx]; decide)⟩
  have hO5 : ∀ {mem4 : Mem} {bytes' : Arr} {Fr : Mem → Prop},
      OutG (base + 2 * C' + 32 * kc') 0 .empty (blks Sp' C' Q) E Fr bytes' .empty mem4 →
      OutS base T' Q (stagedAt Sp' C' ((data ++ piece).size - 0)) 0 .empty E bytes' .empty mem4 :=
    OutS.of_staged hS1 hC' hSQ'
  by_cases hsh : (data ++ piece).size < 2
  · refine decode_piece_runs (u := data) (n := (data ++ piece).size - 0) r a0 b0 «at» hU.hu (by omega)
      (by rw [hstg]) (by omega) e1 hh1 e2 e3 (fun mem h => by
        rw [h]
        exact decode_parts_header_short (input := stagedAt Sp' C' ((data ++ piece).size - 0)) (D := data ++ piece)
          { z with
            staging := linAt 0 0,
            state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - 0) } } (by rw [hfz]; nofun)
          hpart rfl (by rw [Nat.sub_zero]) hsh (by omega) mem3 (OutG.imp hO3 fun _ => hH3))
      (fun _ _ h => by rw [h.2]; exact ⟨rfl, OutG.heap h.1⟩) fun _ => ?_
    rintro mem4 ⟨hO4, rfl⟩
    have hRet := to_list_of_returns (input := stagedAt Sp' C' ((data ++ piece).size - 0)) (Pi := Sp')
      (data := data ++ piece) (F := F) rfl rfl (by omega) (by omega) (a := 0) (b := (data ++ piece).size - 0)
      (Nat.zero_le _) (by omega) (by omega) (by omega)
    simp only [pieceTail, show (0 : Int32) = Int32.ofNat 0 from rfl]
    rw [bind_ok _ _ _ _ _ _ (hRet mem4 (OutG.fr hO4))]
    refine ⟨_, _, rfl, .inl ⟨hsh, rfl, bytes, hsh, ?_, hfz, hpart, hwin, hW, hout, hck, htot, hblk, hB', hho, hbits,
      hfx, hO5 hO4, .inl (hS1.staged hC')⟩⟩
    rw [Nat.sub_zero, Nat.sub_zero, ByteArray.extract_zero_size]
    exact holds_self _
  have h2 : 2 ≤ (data ++ piece).size := by omega
  have hparts := decode_parts_header (E := E) (Loop.piece hnC hp32 hSQ' oq hmem' hFd hFo) hc
    { z with
      staging := linAt 0 0, state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - 0) } }
    hfz hpart rfl hB' hho hbits hfx hblk hwin hW h2 (by omega) hout hck htot hFo
  refine decode_piece_runs (u := data) (n := (data ++ piece).size - 0) r a0 b0 «at» hU.hu (by omega)
    (by rw [hstg]) (by omega) e1 hh1 e2 e3 (fun mem h => by rw [h]; exact hparts mem3 (OutG.imp hO3 fun _ => hH3'))
    (fun a mem h => ?_) fun a => ?_
  · by_cases hh : HdrOk (data ++ piece)[0]!.toNat (data ++ piece)[1]!.toNat
    · exact PartsFrom.staging (fun _ _ h => BodyFrom.staging h) (h.1 hh)
    · obtain ⟨e, rfl, -, hO4⟩ := h.2 hh
      exact ⟨rfl, OutG.heap hO4⟩
  by_cases hh : HdrOk (data ++ piece)[0]!.toNat (data ++ piece)[1]!.toNat
  · have hrun : (fun more => Zlib.Resume.rest ⟨data ++ piece ++ more, hdrWin (data ++ piece) W⟩ ⟨16, .empty⟩) =
        fun more => Zlib.Resume.rest ⟨data ++ (piece ++ more), hdrWin (data ++ piece) W⟩ ⟨16, .empty⟩ :=
      funext fun _ => by rw [ByteArray.append_assoc]
    refine (piece_tail (c := 0) (o := withWin o (Int32.ofNat (hdrWin (data ++ piece) W)))
      (base := base) (s := 0) (mx := mx) (w := hdrWin (data ++ piece) W) (pre := .empty)
      (E := E) (run0 := fun m => Zlib.Resume.rest ⟨data ++ m, hdrWin (data ++ piece) W⟩ ⟨16, .empty⟩) (X := .empty)
      (t := 0) (out := .empty)
      { (zlibOpened { z with
          staging := linAt 0 0, state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - 0) } }
          (hdrWin (data ++ piece) W)) with part := .Body }
      hfz rfl (Nat.zero_le _) (by omega) hS1 hC' hSQ' hFo (fun x s' hx y => ?_) a).mono
      (fun mem h => hrun ▸ h.1 hh) (fun r mem h => ?_)
    · have := Zlib.Resume.rest_ext.ok (more := y) hx
      rwa [ByteArray.append_assoc] at this
    · obtain ⟨r, z'⟩ := r
      exact .inr (.inr ⟨h2, hh, h⟩)
  · rintro mem4 ⟨-, hbad⟩
    obtain ⟨e, rfl, hne, hO4⟩ := hbad hh
    cases e <;> first
      | exact absurd rfl hne
      | exact ⟨_, _, rfl, .inr (.inl ⟨h2, hh, ⟨_, rfl, hne⟩, rfl, bytes, hout, hO5 hO4⟩)⟩

/-- `decode_piece` on a zlib stream or a gzip member paused in its trailer reads
the rest of the trailer from `piece`, the slice's bytes from `at`, the spec's
run ended. -/
theorem decode_piece_trailer {fmt : «core:deflate/Format»} {data piece : ByteArray} {c Q : Nat} {o : Output}
    {base s mx w T T' F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} {z : IS}
    (r : Array UInt8) (a0 b0 «at» : Nat) (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!)
    (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30) (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size)
    (hn : (data ++ piece).size - c ≤ T') (hT : T ≤ T') (hT' : T' < 2 ^ 30)
    (hpre : pre.size ≤ s) (hroom : 2 * (base + 4 * T' + 1024) + 8 * (s + out.size + 273) + 1024 < 2 ^ 32)
    (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (PausedT fmt data c Q o base s mx T pre E run0 X t out z)
      (PieceOut fmt data piece c Q o base s mx w T' pre E run0 X t out) := by
  intro mem ⟨pos, bytes, hpc, hrun, hcd, hsh, hU, hz, hfz, hpart, hout, hck, htot, hsmx, hcodes, hmv,
    ⟨Sp, C, kc, hSt, hSQ, hO⟩, hstd⟩
  have hsz : (data ++ piece).size = data.size + piece.size := ByteArray.size_append
  have husz : (data.extract c data.size).size = data.size - c := by simp
  have hnn : (data.extract c data.size).size + piece.size = (data ++ piece).size - c := by omega
  obtain ⟨Sp', C', kc', mem1, mem2, mem3, e1, e2, e3, hS1, hnC, hC', hO3, hH3, hap, hp32, hh1, -, -, -⟩ :=
    piece_fill F hpre hSt hSQ hO (fun _ _ _ _ _ => trivial) z.unread (data.extract c data.size) piece hU r a0 b0
      «at» hd hab hb0 hs hr (.inr (hSt.ne hstd)) (by rw [hnn]; exact hn) hT hT' (Nat.lt_trans (by decide) hFo) hroom
  obtain ⟨L, hstg, hLC, hC2, -, -, -⟩ := hSt
  rw [hnn] at e1 e2 e3 hS1 hnC
  rw [← extract_tail_append data piece c hcd] at hH3
  have hSQ' : Sp' ≠ Q := by omega
  have hO5 : ∀ {mem4 : Mem} {bytes' : Arr} {out' : ByteArray},
      OutG (base + 2 * C' + 32 * kc') s pre (blks Sp' C' Q) E (fun _ => True) bytes' out' mem4 →
      OutS base T' Q (stagedAt Sp' C' ((data ++ piece).size - c)) s pre E bytes' out' mem4 :=
    OutS.of_staged hS1 hC' hSQ'
  have hDs : ((data ++ piece).extract c (data ++ piece).size).size = (data ++ piece).size - c := by simp
  have hzl : z.format ≠ .Raw := hfz ▸ hz
  have hrun' : run0 piece = .ok () ⟨pos, out ++ .empty⟩ := by rw [ByteArray.append_empty]; exact hrun piece
  have hends : ∀ more, run0 (piece ++ more) = .ok () ⟨pos, out ++ .empty⟩ := fun more => by
    rw [ByteArray.append_empty]; exact hrun _
  have hoe : out = out ++ .empty := ByteArray.append_empty.symm
  have hXe : X = X ++ .empty := ByteArray.append_empty.symm
  have hte : t = t + UInt32.ofNat (ByteArray.empty).size := by
    rw [ByteArray.size_empty, show UInt32.ofNat 0 = 0 from rfl, UInt32.add_zero]
  have hq0 := trRes_extract fmt (data ++ piece) (Nat.le_refl c) (e := (data ++ piece).size)
  rw [Nat.sub_self] at hq0
  have hparts := decode_parts_trailer (input := stagedAt Sp' C' ((data ++ piece).size - c))
    (D := (data ++ piece).extract c (data ++ piece).size) (Pi := Sp') (F := F) rfl (by rw [hDs])
    { z with
      staging := linAt 0 0, state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } }
    hzl hpart (q := 0) rfl (by rw [hDs]) (Nat.zero_le _) (by rw [hDs]; omega) (by omega)
    (P := fun m => OutG (base + 2 * C' + 32 * kc') s pre (blks Sp' C' Q) E (fun _ => True) bytes out m ∧
      Holds Sp' ((data ++ piece).extract c (data ++ piece).size) 0
        ((data ++ piece).extract c (data ++ piece).size).size m) (fun _ h => h.2)
  refine decode_piece_runs (u := data.extract c data.size) (n := (data ++ piece).size - c) r a0 b0 «at» hU.hu
    (by omega) (by rw [hstg]) (by omega) e1 hh1 e2 e3 (fun mem h => by rw [h]; exact hparts mem3 ⟨hO3, hH3⟩)
    (fun _ _ h => ?_) fun a => ?_
  · exact ⟨TrailerRes.staging h.2, OutG.heap h.1.1⟩
  rw [husz]
  obtain ⟨_ | e, z'⟩ := a <;> rintro mem4 ⟨⟨hO4, hH4⟩, hT⟩ <;> have hO5 := hO5 hO4
  · obtain ⟨h4, hck2, rfl⟩ := hT
    dsimp only at h4 hck2
    rw [hfz, hDs] at h4
    rw [hck, htot, hfz, hq0 (by omega) (Nat.le_refl _)] at hck2
    simp only [pieceTail, Builtin.array_len, pure_bind,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<u8>>::from»]
    rw [hoe] at hO5 hsmx
    refine ⟨_, _, rfl, Or.inr ⟨pos, .empty, bytes, hrun', hsmx, by rw [ByteArray.append_empty]; exact hout, hO5,
      .inr (.inl ⟨hz, by rw [hpc]; omega, by rw [hpc, ← hXe, ← hte]; exact hck2, rfl, ?_⟩)⟩⟩
    simp only [skip, hpc, hfz]
    rw [show c + trLen fmt - c = 0 + trLen fmt by omega, ← i32_add]
    rfl
  · rcases hT with ⟨h4, hck2, rfl⟩ | ⟨hsh', rfl, rfl⟩
    · dsimp only at h4 hck2
      rw [hfz, hDs] at h4
      rw [hck, htot, hfz, hq0 (by omega) (Nat.le_refl _)] at hck2
      rw [hoe] at hO5 hsmx
      cases e <;> first
        | exact absurd hck2 (trRes_ne _ _ _ _ _)
        | (simp only [pieceTail, skip]
           exact ⟨_, _, rfl, .inr ⟨pos, .empty, hrun', hsmx, hz, by rw [hpc]; omega,
             by rw [hpc, ← hXe, ← hte]; exact hck2⟩, rfl, bytes, .empty, by rw [ByteArray.append_empty]; exact hout,
             hO5⟩)
    · dsimp only at hsh'
      rw [hfz, hDs] at hsh'
      have hRet := to_list_of_returns (input := stagedAt Sp' C' ((data ++ piece).size - c)) (Pi := Sp')
        (data := (data ++ piece).extract c (data ++ piece).size) (F := F) rfl (by rw [hDs]) (Nat.le_refl _)
        (by omega) (a := 0) (b := (data ++ piece).size - c) (Nat.zero_le _) (by omega) (by omega) (by omega)
      simp only [pieceTail]
      rw [show (0 : Int32) = Int32.ofNat 0 from rfl, bind_ok _ _ _ _ _ _ (hRet mem4 hH4)]
      have hHB : HoldsBytes (((data ++ piece).extract c (data ++ piece).size).extract 0
          ((data ++ piece).size - c)).data (Int32.ofNat ((data ++ piece).size - c - 0))
          ((data ++ piece).extract c (data ++ piece).size) := by
        rw [← hDs, ByteArray.extract_zero_size, Nat.sub_zero]
        exact holds_self _
      rw [hoe] at hO5 hsmx
      subst hpc
      exact ⟨_, _, rfl, Or.inr ⟨pos, .empty, bytes, hrun', hsmx, by rw [ByteArray.append_empty]; exact hout, hO5,
        .inr (.inr ⟨rfl, pos, bytes, rfl, hends, by omega, by omega, hHB, hz, hfz, hpart,
          by rw [ByteArray.append_empty]; exact hout, by rw [ByteArray.append_empty]; exact hck,
          by rw [ByteArray.size_empty, show UInt32.ofNat 0 = 0 from rfl, UInt32.add_zero]; exact htot, hsmx, hcodes,
          hmv, hO5, hS1.staged hC'⟩)⟩⟩

/-- A stream between two pieces of input, paused in its body or its trailer. -/
def Live (fmt : «core:deflate/Format») (data : ByteArray) (c Q : Nat) (o : Output) (base s mx w T : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (z : IS)
    (mem : Mem) : Prop :=
  Paused fmt data c Q o base s mx w T pre E run0 X t out z mem ∨
    PausedT fmt data c Q o base s mx T pre E run0 X t out z mem

section Live
variable {fmt : «core:deflate/Format»} {data : ByteArray} {c Q : Nat} {o : Output} {base s mx w T : Nat}
  {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32} {out : ByteArray} {z : IS}
  {mem : Mem}

/-- `decode_piece` on a stream `Live` between pieces decodes `piece`, the
slice's bytes from `at`, as the spec goes on through it. -/
theorem decode_piece_live {piece : ByteArray} {Lc T' F : Nat} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!)
    (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30) (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size)
    (hn : (data ++ piece).size - c ≤ T') (hT : T ≤ T') (hT' : T' < 2 ^ 30)
    (hpre : pre.size ≤ s) (oq : Outq o pre s mx w)
    (hroom : 2 * (base + 4 * T' + 1024) + 8 * (s + out.size + 273) + 1024 < 2 ^ 32)
    (hmem : base + 4 * T' + 1024 + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ piece).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) (hc : CapOk (run0 piece) s Lc) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (Live fmt data c Q o base s mx w T pre E run0 X t out z)
      (PieceOut fmt data piece c Q o base s mx w T' pre E run0 X t out) := by
  have hsz : (data ++ piece).size = data.size + piece.size := ByteArray.size_append
  rintro mem (h | h)
  · have hcd : c ≤ data.size := by obtain ⟨_, _, _, h, -⟩ := h; exact h
    by_cases hnz : 0 < (data ++ piece).size - c ∨ Staged z
    · exact decode_piece_body r a0 b0 «at» hd hab hb0 hs hr hnz hn hT hT' hpre oq hroom hmem hFd hFo hc mem h
    · exact decode_piece_fresh r a0 b0 «at» hab hb0 hs hr (by omega) hT hT' hFo h fun h' => hnz (.inr h')
  · exact decode_piece_trailer r a0 b0 «at» hd hab hb0 hs hr hn hT hT' hpre hroom hFo mem h

theorem Live.bound (h : Live fmt data c Q o base s mx w T pre E run0 X t out z mem) : s + out.size ≤ mx := by
  rcases h with ⟨_, _, _, _, _, _, _, _, _, _, _, h, -⟩ | ⟨_, _, _, _, _, _, _, _, _, _, _, _, _, h, -⟩ <;> exact h

/-- A live stream keeps at most `unreadBits / 8` bytes unread. -/
theorem Live.unread (h : Live fmt data c Q o base s mx w T pre E run0 X t out z mem) :
    data.size - c ≤ unreadBits / 8 := by
  rcases h with ⟨_, _, _, _, _, _, _, _, _, _, _, _, _, h, -⟩ | ⟨_, _, _, _, _, h, -⟩
  · exact h
  · have : trLen fmt ≤ 8 := by cases fmt <;> decide
    simp only [unreadBits]; omega

theorem Live.outS (h : Live fmt data c Q o base s mx w T pre E run0 X t out z mem) :
    ∃ bytes, z.output = outWith o bytes (s + out.size) ∧ OutS base T Q z.staging s pre E bytes out mem := by
  rcases h with ⟨_, bytes, _, _, _, _, _, _, h1, _, _, _, _, _, h2, -⟩ |
    ⟨_, bytes, _, _, _, _, _, _, _, _, h1, _, _, _, _, _, h2, -⟩ <;> exact ⟨bytes, h1, h2⟩

/-- From a live stream, the run on more input writes what the run on less
writes, and more. -/
theorem Live.prefix (h : Live fmt data c Q o base s mx w T pre E run0 X t out z mem) (x y : ByteArray) :
    ∃ z, (Zlib.Result.state (run0 (x ++ y))).out = (Zlib.Result.state (run0 x)).out ++ z := by
  rcases h with ⟨_, _, _, _, _, _, _, _, _, _, _, _, hS, -⟩ | ⟨_, _, _, hr, -⟩
  · exact hS.prefix x y
  · exact ⟨.empty, by rw [hr, hr, ByteArray.append_empty]⟩

/-- From a live stream, the run writes what was written before it, and more. -/
theorem Live.out_le (h : Live fmt data c Q o base s mx w T pre E run0 X t out z mem) (x : ByteArray) :
    out.size ≤ (Zlib.Result.state (run0 x)).out.size := by
  rcases h with ⟨_, _, _, _, _, _, _, _, _, _, _, _, hS, -⟩ | ⟨_, _, _, hr, -⟩
  · exact hS.out_le x
  · rw [hr]; exact Nat.le_refl _

/-- A raw stream is live only in its body. -/
theorem Live.raw (h : Live .Raw data c Q o base s mx w T pre E run0 X t out z mem) :
    Paused .Raw data c Q o base s mx w T pre E run0 X t out z mem := by
  rcases h with h | ⟨_, _, _, _, _, _, _, h, -⟩
  · exact h
  · exact absurd rfl h

/-- A raw stream fails only as `Fails` allows. -/
theorem Bad.raw {D : ByteArray} {R : Zlib.Result Unit} {e : «core:deflate/DeflateError»}
    (h : Bad .Raw D R s mx out X t e) : Fails R s mx e := by
  rcases h with h | ⟨_, _, _, _, h, -⟩
  · exact h
  · exact absurd rfl h

end Live

/-- What a stop goes on with is a run of the spec's steps, so it has any
property the steps have and `bind` keeps. -/
theorem Cont.closed {P : {α : Type} → Zlib.Dec α → Prop} (hP : Zlib.Steps.Closed P) {st : St} {Q : Nat} {mem : Mem}
    {pos b : Nat} {blk : OB} {lb : Bool} {k : Dec Unit} (h : Cont st Q mem pos b blk lb k) : P k := by
  have hb : ∀ lb, P (afterB lb) := fun lb => by
    cases lb
    · exact hP.rest
    · exact hP.pure _
  cases blk with
  | None => exact h ▸ hP.rest
  | Stored len =>
    obtain ⟨r, -, -, -, -, rfl⟩ := h
    exact hP.bind (hP.copy r) fun _ => hb lb
  | Coded =>
    obtain ⟨lt, dt, -, -, -, -, -, -, -, -, -, -, -, rfl⟩ := h
    exact hP.bind (hP.codesRest _ _) fun _ => hb lb

/-- A stop on an output whose first bytes `D` are dropped, where what is left
holds a window: the spec's run from it is the run from the whole output, with
`D` put back. -/
theorem Stop.drop {data : ByteArray} {a w Q : Nat} {run0 : Run} {st : St} {blk : OB} {lb : Bool}
    {D out : ByteArray} {mem : Mem} (h : Stop data a w run0 Q st blk lb (D ++ out) mem)
    (hw : D.size = 0 ∨ w ≤ out.size) :
    ∃ run1 : Run, (∀ more, run0 more = Zlib.Window.Result.prepend D (run1 more)) ∧
      Stop data a w run1 Q st blk lb out mem := by
  obtain ⟨pos, b, k, hst, hB, hT, hf, hlo, hb, hk, hrun⟩ := h
  exact ⟨fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩,
    fun more => (hrun more).trans ((Cont.closed Zlib.Window.keeps hk).prepend _ D out w pos hw),
    pos, b, k, hst, hB, hT, hf, hlo, hb, hk, fun _ => rfl⟩

/-- A stop on input that lost bytes before where its piece starts: the same
stop, `d` bytes earlier, where the spec's run is the run on the whole input
with the position moved past the bytes lost. -/
theorem Stop.shift {data : ByteArray} {a w Q : Nat} {run0 : Run} {st : St} {blk : OB} {lb : Bool}
    {out : ByteArray} {mem : Mem} (d : Nat) (h : Stop data a w run0 Q st blk lb out mem) (hd : d < a) :
    ∃ run1 : Run, (∀ more, run0 more = Zlib.Shift.Result.unshift (data.extract 0 d) (run1 more)) ∧
      Stop (data.extract d data.size) (a - d) w run1 Q st blk lb out mem := by
  obtain ⟨pos, b, k, hst, hB, hT, hf, hlo, hb, hk, hrun⟩ := h
  obtain ⟨f1, f2, f3, f4⟩ := hf
  have hP : (data.extract 0 d).size = d := by simp; omega
  have hD : (data.extract d data.size).size = data.size - d := by simp
  have hpos : pos - 8 * d + 8 * d = pos := by omega
  refine ⟨fun more => k ⟨data.extract d data.size ++ more, w⟩ ⟨pos - 8 * d, out⟩, fun more => ?_,
    pos - 8 * d, b, k, ?_, ⟨hB.hc, hB.hm, by rw [hB.he, hD]; congr 1; omega, hB.ha⟩, hT,
    ⟨by rw [hD]; omega, by omega, by rw [hD]; omega, f4⟩, by omega, hb, ?_, fun _ => rfl⟩
  · have hsplit : data ++ more = data.extract 0 d ++ (data.extract d data.size ++ more) := by
      rw [← ByteArray.append_assoc, Zlib.Shift.extract_split _ (by omega)]
    have e := (Cont.closed Zlib.Shift.shifts hk).unshift (data.extract 0 d) (data.extract d data.size ++ more) out w
      (pos - 8 * d)
    rw [hP, hpos] at e
    rw [hrun, hsplit, e]
  · conv => lhs; rw [hst]
    simp only [seekIn, seek, lsb_drop, hpos]
    congr 2
    omega
  · cases blk with
    | None => exact hk
    | Coded => exact hk
    | Stored _ =>
      obtain ⟨r, h1, h2, h3, h4, h5⟩ := hk
      exact ⟨r, h1, h2, by omega, h4, h5⟩

end TranslatedInflatePiece
