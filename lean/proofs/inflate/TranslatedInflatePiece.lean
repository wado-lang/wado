import TranslatedInflateGzip
import Zlib.Shift

/-!
# `InflateStream::decode_piece` decodes a piece of input on from where it stopped

`decode_piece` copies the bytes the last piece left unread and the new piece
into a fresh block, runs `decode_parts` on it, and gives the block back.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateFast TranslatedInflateOutput TranslatedInflateStream
  TranslatedInflateGzip

namespace TranslatedInflatePiece

/-- A frame on the table block alone holds where that block keeps its bytes. -/
theorem Supported.tabs {Fr : Mem → Prop} {Q : Nat} {mem mem' : Mem} (hFr : Supported Fr [(Q, 5800)])
    (h : Fr mem) (hsz : mem.bytes.size ≤ mem'.bytes.size)
    (hQ : ∀ j, Q ≤ j → j < Q + 5800 → mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]!) :
    Fr mem' :=
  hFr mem mem' h hsz fun x hx j h1 h2 => by rw [List.mem_singleton] at hx; subst hx; exact hQ j h1 h2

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
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7,
    ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩, hH⟩ := h
  have hl := hh.core.tiles.length
  have h32 := hh.core.hfr32
  have hk31 := growths_le hk e5
  obtain ⟨mem', p, bs', bins', fr', hu, hh', hfr', hbl, hpb, hp32, hsz, hap, hc, hko⟩ :=
    unwritten_ok mem F n hh hn0 hn (by omega) (by omega)
  have hQ := hS (Q, 5800) (List.mem_singleton_self _)
  have hap' := hap Q 5800 hQ.1
  have hpQ : p ≠ Q := by omega
  have hQk : ∀ j, Q ≤ j → j < Q + 5800 →
      mem'.bytes[j]! = mem.bytes[j]! ∧ mem'.written[j]! = mem.written[j]! :=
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
    Supported.tabs hFr hF0 hsz hQk,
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
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7,
    ⟨b1, b2, b3, hF0, hpr, hown, hS, hA, bs, bins, fr, k, hh, hfr, hk⟩, hH⟩ := h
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
    Supported.tabs hFr hF0 (by omega) hQk,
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
    Supported.tabs hFr hm (Nat.le_of_eq ht.1.symm) (hQt ht)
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

/-- A raw stream between two pieces of input: stopped in its body on `data`
from `a`, with the bytes from `c`, where the stop's buffer starts, kept unread,
`out` written within `max`, and no block of input in the heap. -/
def Paused (data : ByteArray) (c Q : Nat) (o : Output) (base s mx w : Nat) (pre : ByteArray) (E : List (Nat × Nat))
    (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (z : IS) (mem : Mem) : Prop :=
  ∃ a bytes, a ≤ c ∧ c ≤ data.size ∧ z.state.next = Int32.ofNat (c - a) ∧
    HoldsBytes z.unread.repr z.unread.used (data.extract c data.size) ∧ z.format = .Raw ∧ z.part = .Body ∧
    z.output = outWith o bytes (s + out.size) ∧ z.checksum = chkOf z.format X ∧ z.total = t ∧
    s + out.size ≤ mx ∧ Stop data a w run0 Q z.state z.block z.last_block out mem ∧
    OutG base s pre [(Q, 5800)] E (fun _ => True) bytes out mem
/-- A streaming decoder fails with `e` only where the run `R` allows it, and
never for want of input: it pauses there instead. -/
def Fails (R : Zlib.Result Unit) (s mx : Nat) (e : «core:deflate/DeflateError») : Prop :=
  e ≠ .TruncatedDeflateData ∧ ErrOk R s mx e

/-- A bound the run's output stays within counts for nothing: a failure under
one such bound is a failure under any other. -/
theorem Fails.rebound {R : Zlib.Result Unit} {s m m' : Nat} {e : «core:deflate/DeflateError»}
    (h : Fails R s m e) (hm : s + R.state.out.size ≤ m) (hm' : s + R.state.out.size ≤ m') : Fails R s m' e := by
  obtain ⟨hne, h⟩ := h
  refine ⟨hne, ?_⟩
  cases R with
  | ok a st => exact absurd h.1 (by simp only [Result.state] at hm; omega)
  | error err st =>
    intro ht
    rcases h ht with h | ⟨h1, -⟩
    · exact .inl h
    · simp only [Result.state] at hm; omega

/-- How `decode_piece` leaves a stream `Paused` on `data` from `c`, given
`piece`: paused again on `data ++ piece`, with the run going on through it, or
past the stream's end where the spec ends, or failed as `Fails` allows. The
output's frontier moves past `base'`. -/
def PieceOut (data piece : ByteArray) (c Q : Nat) (o : Output) (base' s mx w : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) : RI × IS → Mem → Prop
  | (.Ok m, z'), mem => (m = Int32.ofNat piece.size ∧ ∃ c' y, Paused (data ++ piece) c' Q o base' s mx w pre E
        (fun more => run0 (piece ++ more)) (X ++ y) (t + UInt32.ofNat y.size) (out ++ y) z' mem) ∨
      ∃ pos y bytes, run0 piece = .ok () ⟨pos, out ++ y⟩ ∧ s + (out ++ y).size ≤ mx ∧ z'.part = .End ∧
        z'.output = outWith o bytes (s + (out ++ y).size) ∧
        m = Int32.ofNat ((pos + 7) / 8 - c) - Int32.ofNat (data.size - c) ∧
        OutG base' s pre [(Q, 5800)] E (fun _ => True) bytes (out ++ y) mem
  | (.Err e, z'), mem => Fails (run0 piece) s mx e ∧ z'.failed = true ∧ ∃ bytes y,
      z'.output = outWith o bytes (s + (out ++ y).size) ∧
      OutG base' s pre [(Q, 5800)] E (fun _ => True) bytes (out ++ y) mem

/-- `decode_piece` on a `Paused` raw stream decodes `piece`, the slice's bytes
from `at`, as the spec goes on through it. -/
theorem decode_piece_raw {data piece : ByteArray} {c Q : Nat} {o : Output} {base s mx Lc w F : Nat}
    {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32} {out : ByteArray} {z : IS}
    (r : Array UInt8) (a0 b0 «at» : Nat) (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!)
    (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30) (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size)
    (hn0 : 0 < piece.size) (hn : (data ++ piece).size - c < 2 ^ 30) (hpre : pre.size ≤ s) (oq : Outq o pre s mx w)
    (hroom : base + 8 * (s + out.size + 273) + 1024 + wide ((data ++ piece).size - c) < 2 ^ 32)
    (hmem : base + wide ((data ++ piece).size - c) + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ piece).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) (hc : CapOk (run0 piece) s Lc) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (Paused data c Q o base s mx w pre E run0 X t out z)
      (PieceOut data piece c Q o (base + wide ((data ++ piece).size - c)) s mx w pre E run0 X t out) := by
  intro mem ⟨a, bytes, hac, hcd, hnext, hU, hfmt, hpart, hout, hck, htot, hsmx, hStop, hO⟩
  have hsz : (data ++ piece).size = data.size + piece.size := ByteArray.size_append
  have husz : (data.extract c data.size).size = data.size - c := by simp
  have hnn : (data.extract c data.size).size + piece.size = (data ++ piece).size - c := by omega
  obtain ⟨p, mem1, mem2, mem3, e1, e2, e3, hO3, hH3, hap, hp32, hc3, hsz3, hQ3⟩ :=
    piece_fill F hpre hO (fun _ _ _ _ _ => trivial) z.unread (data.extract c data.size) piece hU r a0 b0 «at» hd
      hab hb0 hs hr hn0 (by rw [hnn]; omega) (Nat.lt_trans (by decide) hFo) (by rw [hnn]; exact hroom)
  rw [hnn] at e1 e2 e3 hO3 hap hp32
  rw [husz] at e2 e3
  rw [← extract_tail_append data piece c hcd] at hH3
  have hS3 := Supported.tabs (Stop.supported (List.mem_singleton_self _))
    (Stop.reanchor piece c hStop hnext hac hcd (by omega)) hsz3 hQ3
  obtain ⟨pos, b, k, hseek, hB, hT, hf, hlo, hb, hk, hrun⟩ := hS3
  simp only [«core:deflate/core:deflate/InflateStream::decode_piece»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hU.hu, husz, pure_bind, input_slice, i32_add,
    i32_lit]
  rw [show data.size - c + piece.size = (data ++ piece).size - c by omega, bind_ok _ _ _ _ _ _ e1]
  rw [bind_ok _ _ _ _ _ _ e2]
  rw [bind_ok _ _ _ _ _ _ e3]
  simp only [«core:linear/core:linear/LinearArray<u8>::len», pure_bind, Bool.not_false, ↓reduceIte]
  have hR : k ⟨data ++ piece, w⟩ ⟨pos, out⟩ = run0 piece := by
    have := hrun .empty
    simp only [ByteArray.append_empty] at this
    exact this.symm
  have hkr : (fun more => k ⟨data ++ piece ++ more, w⟩ ⟨pos, out⟩) = fun more => run0 (piece ++ more) :=
    funext fun more => (hrun more).symm
  have hpQ : p ≠ Q := by omega
  have hFd1 : (data ++ piece).size * 8 + 2 ^ 16 < F := Nat.lt_of_le_of_lt (Nat.le_mul_of_pos_left _ (by decide)) hFd
  have hFl : 2 * ((data ++ piece).size * 8 + 2) < F :=
    Nat.lt_of_le_of_lt (Nat.mul_le_mul_left 2 (Nat.add_le_add_left (by decide) _)) hFd
  refine Reaches.bind (decode_parts_raw_resumes (input := linAt p ((data ++ piece).size - c)) (data := data ++ piece)
    (a := c) (Pi := p) (mi := (data ++ piece).size - c)
    { hpi := rfl, hil := rfl, hdi := Nat.le_refl _, hPi := hp32, hPQ := hpQ, oq := oq, hmem := hmem,
      hF := Nat.lt_trans (by decide) hFo, hFd := hFd1, hFl := hFl }
    (run0 piece) hc
    { z with state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } } X t hfmt hpart
    rfl hout hseek hB hf hlo hb hsmx hR hck htot hFo) ?_ mem3 ⟨OutG.imp hO3 fun _ => ⟨hH3, hT⟩, hk⟩
  rintro ⟨_ | e, z'⟩ mem4 hD
  · obtain ⟨z'', rfl, st2, pos2, b2, bytes2, y, hR2, hs2, -, -, -, -, rfl, hO4⟩ := hD
    obtain ⟨mem5, hdrop, hO5, -, -, -⟩ :=
      OutG.drop F hpre (OutG.imp hO4 fun _ => trivial) (fun _ _ _ _ _ => trivial) hpQ
    simp only [Builtin.array_len, pure_bind,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<u8>>::from»]
    rw [bind_ok _ _ _ _ _ _ hdrop]
    refine ⟨_, _, rfl, Or.inr ⟨pos2, y, bytes2, hR2, hs2, rfl, rfl, ?_, hO5⟩⟩
    simp only [withB, seekIn]
    rw [show ((pos2 + 7) / 8 * 8 + 0) / 8 = (pos2 + 7) / 8 by omega]
  · obtain ⟨hE, st2, o', blk, lb, bytes2, y, rfl, -, -, rfl, hO4, hT4⟩ := hD
    have hP4 : Piece (data ++ piece) c p mem4 := by
      obtain ⟨_, _, _, _, _, _, _, _, _, _, ⟨_, _, _, h, _⟩, _⟩ := hO4
      exact h
    obtain ⟨mem5, hdrop, hO5, -, hsz5, hQ5⟩ :=
      OutG.drop F hpre (OutG.imp hO4 fun _ => trivial) (fun _ _ _ _ _ => trivial) hpQ
    by_cases he : e = .TruncatedDeflateData
    · subst he
      obtain ⟨hS4, hs4⟩ := hT4 rfl
      rw [hkr] at hS4
      have hS5 := Supported.tabs (Stop.supported (List.mem_singleton_self _)) hS4 (Nat.le_of_eq hsz5.symm) hQ5
      obtain ⟨pos3, b3, k3, hseek3, hB3, -, hf3, hlo3, -, -, -⟩ := hS4
      have hnx : st2.next = Int32.ofNat ((pos3 + b3) / 8 - c) := by rw [hseek3]; rfl
      have hDs : ((data ++ piece).extract c (data ++ piece).size).size = (data ++ piece).size - c := by simp
      have hf31 := hf3.2.2.1
      have hRet := to_list_of_returns (input := linAt p ((data ++ piece).size - c)) (Pi := p)
        (data := (data ++ piece).extract c (data ++ piece).size) (F := F) rfl (by rw [hDs]) (Nat.le_refl _)
        (by omega) (a := (pos3 + b3) / 8 - c) (b := (data ++ piece).size - c) (by omega) (by omega) (by omega) (by omega)
      simp only [withB, hnx, hB3.he]
      rw [bind_ok _ _ _ _ _ _ (hRet mem4 hP4), bind_ok _ _ _ _ _ _ hdrop]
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
      exact ⟨_, _, rfl, Or.inl ⟨rfl, (pos3 + b3) / 8, y, c, bytes2, by omega, by omega, hnx, hHB, hfmt, hpart, rfl,
        rfl, rfl, hs4, hS5, hO5⟩⟩
    · cases e <;> first
        | exact absurd rfl he
        | (simp only [withB]; rw [bind_ok _ _ _ _ _ _ hdrop]; exact ⟨_, _, rfl, ⟨he, hE⟩, rfl, bytes2, y, rfl, hO5⟩)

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
