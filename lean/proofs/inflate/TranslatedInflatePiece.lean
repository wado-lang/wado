import TranslatedInflateGzip
import TranslatedInflateResume
import Zlib.Shift

/-!
# `InflateStream::decode_piece` decodes a piece of input on from where it stopped

`decode_piece` copies the bytes the last piece left unread and the new piece
into a fresh block, runs `decode_parts` on it, and gives the block back.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateFast TranslatedInflateOutput TranslatedInflateStream
  TranslatedInflateGzip TranslatedInflateResume TranslatedInflateNew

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

/-- A stream of format `fmt` between two pieces of input: stopped in its body
on `data` from `a`, with the bytes from `c`, where the stop's buffer starts,
kept unread, `out` written within `max`, no block of input in the heap, and the
spec's run on `data` alone short of its end. -/
def Paused (fmt : «core:deflate/Format») (data : ByteArray) (c Q : Nat) (o : Output) (base s mx w : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (z : IS)
    (mem : Mem) : Prop :=
  ∃ a bytes, a ≤ c ∧ c ≤ data.size ∧ z.state.next = Int32.ofNat (c - a) ∧
    HoldsBytes z.unread.repr z.unread.used (data.extract c data.size) ∧ z.format = fmt ∧
    z.part = .Body ∧ z.output = outWith o bytes (s + out.size) ∧ z.checksum = chkOf z.format X ∧ z.total = t ∧
    s + out.size ≤ mx ∧ Stop data a w run0 Q z.state z.block z.last_block out mem ∧
    OutG base s pre [(Q, 5800)] E (fun _ => True) bytes out mem ∧ ∀ st, run0 .empty ≠ .ok () st

/-- A zlib stream or a gzip member between two pieces of input, its blocks
ended where the spec's run ends on any more input, and its trailer due at byte
`c` of `data`, short of all its bytes: the bytes from `c` kept unread, `out`
written within `max`, and no block of input in the heap. -/
def PausedT (fmt : «core:deflate/Format») (data : ByteArray) (c Q : Nat) (o : Output) (base s mx : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (z : IS)
    (mem : Mem) : Prop :=
  ∃ pos bytes, (pos + 7) / 8 = c ∧ (∀ more, run0 more = .ok () ⟨pos, out⟩) ∧ c ≤ data.size ∧
    data.size < c + trLen fmt ∧ HoldsBytes z.unread.repr z.unread.used (data.extract c data.size) ∧ fmt ≠ .Raw ∧
    z.format = fmt ∧ z.part = .Trailer ∧ z.output = outWith o bytes (s + out.size) ∧ z.checksum = chkOf z.format X ∧
    z.total = t ∧ s + out.size ≤ mx ∧ z.state.codes = codesAt Q ∧ z.state.«$moved» = false ∧
    OutG base s pre [(Q, 5800)] E (fun _ => True) bytes out mem

/-- A zlib stream between two pieces of input, short of its header's two bytes:
those it has kept unread, no output yet, the window it allows `W`, and no
block of input in the heap. -/
def PausedH (data : ByteArray) (Q : Nat) (o : Output) (base W : Nat) (E : List (Nat × Nat)) (z : IS) (mem : Mem) :
    Prop :=
  ∃ bytes, data.size < 2 ∧ HoldsBytes z.unread.repr z.unread.used data ∧ z.format = .Zlib ∧ z.part = .Header ∧
    z.window = Int32.ofNat W ∧ W ≤ 32768 ∧ z.output = outWith o bytes 0 ∧ z.checksum = chkOf .Zlib .empty ∧
    z.total = 0 ∧ z.block = .None ∧ Base z.state data 0 Q ∧ z.state.hold = 0 ∧ z.state.bits = 0 ∧
    z.state.fixed = false ∧ OutG base 0 .empty [(Q, 5800)] E (fun _ => True) bytes .empty mem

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
def Tail (fmt : «core:deflate/Format») (D : ByteArray) (q c d n Q : Nat) (o : Output) (base s mx : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run1 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (m : Int32)
    (z : IS) (mem : Mem) : Prop :=
  (fmt = .Raw ∧ z.part = .End ∧ m = Int32.ofNat (q - c) - Int32.ofNat (d - c)) ∨
    (fmt ≠ .Raw ∧ q + trLen fmt ≤ D.size ∧ trRes fmt D q (chkOf fmt X) t = .Ok ∧ z.part = .End ∧
      m = Int32.ofNat (q + trLen fmt - c) - Int32.ofNat (d - c)) ∨
    (m = Int32.ofNat n ∧ PausedT fmt D q Q o base s mx pre E run1 X t out z mem)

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
with the spec's blocks ended there as `Tail` says, or failed as `Bad` allows.
The output's frontier moves past `base'`. -/
def PieceOut (fmt : «core:deflate/Format») (data piece : ByteArray) (c Q : Nat) (o : Output) (base' s mx w : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) :
    RI × IS → Mem → Prop
  | (.Ok m, z'), mem => (m = Int32.ofNat piece.size ∧ ∃ c' y, Paused fmt (data ++ piece) c' Q o base' s mx w pre E
        (fun more => run0 (piece ++ more)) (X ++ y) (t + UInt32.ofNat y.size) (out ++ y) z' mem) ∨
      ∃ pos y bytes, run0 piece = .ok () ⟨pos, out ++ y⟩ ∧ s + (out ++ y).size ≤ mx ∧
        z'.output = outWith o bytes (s + (out ++ y).size) ∧
        OutG base' s pre [(Q, 5800)] E (fun _ => True) bytes (out ++ y) mem ∧
        Tail fmt (data ++ piece) ((pos + 7) / 8) c data.size piece.size Q o base' s mx pre E
          (fun more => run0 (piece ++ more)) (X ++ y) (t + UInt32.ofNat y.size) (out ++ y) m z' mem
  | (.Err e, z'), mem => Bad fmt (data ++ piece) (run0 piece) s mx out X t e ∧ z'.failed = true ∧ ∃ bytes y,
      z'.output = outWith o bytes (s + (out ++ y).size) ∧
      OutG base' s pre [(Q, 5800)] E (fun _ => True) bytes (out ++ y) mem

/-- The frame `decode_parts` runs in on the block at `p` that `decode_piece`
fills with `D`'s bytes from `c`. -/
theorem Loop.piece {D : ByteArray} {c p Q : Nat} {o : Output} {base s mx Lc w F : Nat} {pre : ByteArray}
    (hp32 : p + (D.size - c) < 2 ^ 32) (hpQ : p ≠ Q) (oq : Outq o pre s mx w)
    (hmem : base + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32) (hFd : 2 * (D.size * 8 + 2 ^ 16) < F)
    (hFo : 2 ^ 31 < F) : Loop (linAt p (D.size - c)) D c p (D.size - c) Q o base s mx Lc w F pre :=
  { hpi := rfl, hil := rfl, hdi := Nat.le_refl _, hPi := hp32, hPQ := hpQ, oq := oq, hmem := hmem,
    hF := Nat.lt_trans (by decide) hFo,
    hFd := Nat.lt_of_le_of_lt (Nat.le_mul_of_pos_left _ (by decide)) hFd,
    hFl := Nat.lt_of_le_of_lt (Nat.mul_le_mul_left 2 (Nat.add_le_add_left (by decide) _)) hFd }

/-- What `decode_piece` does once `decode_parts` answers, on the `n`-byte
block at `p` holding the `kept` bytes it kept and the `len` of the piece. -/
def pieceTail (p n kept len : Nat) (a : RU × IS) : Wado.M (RI × IS) :=
  match a.1 with
  | .Ok => do
    let l ← «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<u8>>::from» #[]
    «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» { ptr := Int32.ofNat p, bytes := Int32.ofNat n }
    pure (.Ok (a.2.state.next - Int32.ofNat kept), { a.2 with unread := l })
  | .Err .TruncatedDeflateData => do
    let l ← «core:linear/core:linear/LinearArray<u8>::to_list_of<u8>» (linAt p n) a.2.state.next a.2.state.end
    «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» { ptr := Int32.ofNat p, bytes := Int32.ofNat n }
    pure (.Ok (Int32.ofNat len), { a.2 with unread := l })
  | .Err e => do
    «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» { ptr := Int32.ofNat p, bytes := Int32.ofNat n }
    pure (.Err e, { a.2 with failed := true })

/-- Once `decode_parts` decodes the block of `data`'s bytes from `c` and
`piece` as a stream `z` resumed in its body, `decode_piece` leaves it as
`PieceOut` says. -/
theorem piece_tail {fmt : «core:deflate/Format»} {data piece : ByteArray} {c p Q : Nat} {o : Output}
    {base s mx w F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} (z : IS) (hfz : z.format = fmt) (hpart : z.part = .Body) (hcd : c ≤ data.size)
    (hn : (data ++ piece).size - c < 2 ^ 30) (hpre : pre.size ≤ s) (hpQ : p ≠ Q) (hFo : 2 ^ 31 < F)
    (hends : ∀ x s', run0 x = .ok () s' → ∀ y, run0 (x ++ y) = .ok () s') (a : RU × IS) :
    Reaches F (pieceTail p ((data ++ piece).size - c) (data.size - c) piece.size a)
      (PartsFrom fmt ((data ++ piece).extract c (data ++ piece).size)
        (BodyFrom (data ++ piece) c p ((data ++ piece).size - c) Q z o base s mx w pre E (run0 piece)
          (fun more => run0 (piece ++ more)) out X t) a)
      (PieceOut fmt data piece c Q o base s mx w pre E run0 X t out) := by
  have hDs : ((data ++ piece).extract c (data ++ piece).size).size = (data ++ piece).size - c := by simp
  obtain ⟨r, z'⟩ := a
  rintro mem4 (⟨hne, hD⟩ | ⟨z'', hD, hT⟩)
  rotate_left
  · obtain ⟨st2, pos2, b2, bytes2, y, hR2, hs2, hB2, hf2, hlo2, hb2, rfl, hO4⟩ := hD
    obtain ⟨mem5, hdrop, hO5, -, -, -⟩ :=
      OutG.drop F hpre (OutG.imp hO4 fun _ => trivial) (fun _ _ _ _ _ => trivial) hpQ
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
      rw [bind_ok _ _ _ _ _ _ hdrop]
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
        rw [bind_ok _ _ _ _ _ _ hdrop]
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
               rw [bind_ok _ _ _ _ _ _ hdrop]
               exact ⟨_, _, rfl, .inr ⟨pos2, y, hR2, hs2, hzl, by omega, hck2⟩, rfl, bytes2, y, rfl, hO5⟩)
        · have hP4 : Piece (data ++ piece) c p mem4 := by
            obtain ⟨_, _, _, _, _, _, _, _, _, _, ⟨_, _, _, h, _⟩, _⟩ := hO4
            exact h.1
          have hRet := to_list_of_returns (input := linAt p ((data ++ piece).size - c)) (Pi := p)
            (data := (data ++ piece).extract c (data ++ piece).size) (F := F) rfl (by rw [hDs]) (Nat.le_refl _)
            (by omega) (a := (pos2 + 7) / 8 - c) (b := (data ++ piece).size - c) (by omega) (by omega)
            (by omega) (by omega)
          simp only [pieceTail, withB, hnx, hse]
          rw [bind_ok _ _ _ _ _ _ (hRet mem4 hP4), bind_ok _ _ _ _ _ _ hdrop]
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
            hzl, hfz, rfl, rfl, rfl, rfl, hs2, hB2.hc, hB2.hm, hO5⟩)⟩⟩
  · rcases r with _ | e
    · exact absurd rfl hne
    obtain ⟨hE, st2, o', blk, lb, bytes2, y, rfl, -, -, rfl, hO4, hT4⟩ := hD
    have hP4 : Piece (data ++ piece) c p mem4 := by
      obtain ⟨_, _, _, _, _, _, _, _, _, _, ⟨_, _, _, h, _⟩, _⟩ := hO4
      exact h
    obtain ⟨mem5, hdrop, hO5, -, hsz5, hQ5⟩ :=
      OutG.drop F hpre (OutG.imp hO4 fun _ => trivial) (fun _ _ _ _ _ => trivial) hpQ
    by_cases he : e = .TruncatedDeflateData
    · subst he
      obtain ⟨hS4, hs4⟩ := hT4 rfl
      have hS5 := Supported.tabs (Stop.supported (List.mem_singleton_self _)) hS4 (Nat.le_of_eq hsz5.symm) hQ5
      obtain ⟨pos3, b3, k3, hseek3, hB3, -, hf3, hlo3, -, -, -⟩ := hS4
      have hnx : st2.next = Int32.ofNat ((pos3 + b3) / 8 - c) := by rw [hseek3]; rfl
      have hf31 := hf3.2.2.1
      have hRet := to_list_of_returns (input := linAt p ((data ++ piece).size - c)) (Pi := p)
        (data := (data ++ piece).extract c (data ++ piece).size) (F := F) rfl (by rw [hDs]) (Nat.le_refl _)
        (by omega) (a := (pos3 + b3) / 8 - c) (b := (data ++ piece).size - c) (by omega) (by omega) (by omega) (by omega)
      simp only [pieceTail, withB, hnx, hB3.he]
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
      refine ⟨_, _, rfl, Or.inl ⟨rfl, (pos3 + b3) / 8, y, c, bytes2, by omega, by omega, hnx, hHB, hfz, hpart, rfl,
        rfl, rfl, hs4, hS5, hO5, fun st h => ?_⟩⟩
      simp only [ByteArray.append_empty] at h
      rw [h] at hE
      cases hE.2
    · cases e <;> first
        | exact absurd rfl he
        | (simp only [pieceTail, withB]; rw [bind_ok _ _ _ _ _ _ hdrop]
           exact ⟨_, _, rfl, .inl ⟨he, hE⟩, rfl, bytes2, y, rfl, hO5⟩)

/-- `decode_piece` on a stream `Paused` in its body decodes `piece`, the
slice's bytes from `at`, as the spec goes on through it. -/
theorem decode_piece_body {fmt : «core:deflate/Format»} {data piece : ByteArray} {c Q : Nat} {o : Output}
    {base s mx Lc w F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} {z : IS} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!)
    (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30) (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size)
    (hn0 : 0 < piece.size) (hn : (data ++ piece).size - c < 2 ^ 30) (hpre : pre.size ≤ s) (oq : Outq o pre s mx w)
    (hroom : base + 8 * (s + out.size + 273) + 1024 + wide ((data ++ piece).size - c) < 2 ^ 32)
    (hmem : base + wide ((data ++ piece).size - c) + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ piece).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) (hc : CapOk (run0 piece) s Lc) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (Paused fmt data c Q o base s mx w pre E run0 X t out z)
      (PieceOut fmt data piece c Q o (base + wide ((data ++ piece).size - c)) s mx w pre E run0 X t out) := by
  intro mem ⟨a, bytes, hac, hcd, hnext, hU, hfz, hpart, hout, hck, htot, hsmx, hStop, hO, _⟩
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
  refine Reaches.bind (decode_parts_body_resumes (Loop.piece hp32 hpQ oq hmem hFd hFo) (run0 piece) hc
    { z with state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } } X t hpart
    rfl hout hseek hB hf hlo hb hsmx hR hck htot hFo) ?_ mem3 ⟨OutG.imp hO3 fun _ => ⟨hH3, hT⟩, hk⟩
  intro a
  rw [hkr]
  subst hfz
  exact piece_tail _ rfl hpart hcd (by omega) hpre hpQ hFo (fun x _ hx y => hStop.ends (x := x) hx y) a

/-- How `decode_piece` leaves a zlib stream `PausedH` on `data`, given `piece`:
paused again where the two still fall short of the header; failed where they
start with a header the spec does not read; and past a header it reads, on
into the body as `PieceOut` says, from byte 0 under the window `hdrWin`. The
output's frontier moves past `base'`. -/
def PieceOutH (data piece : ByteArray) (Q : Nat) (o : Output) (base' mx W : Nat) (E : List (Nat × Nat)) :
    RI × IS → Mem → Prop
  | (r, z'), mem =>
    ((data ++ piece).size < 2 ∧ r = .Ok (Int32.ofNat piece.size) ∧ PausedH (data ++ piece) Q o base' W E z' mem) ∨
    (2 ≤ (data ++ piece).size ∧ ¬ HdrOk (data ++ piece)[0]!.toNat (data ++ piece)[1]!.toNat ∧
      (∃ e, r = .Err e ∧ e ≠ .TruncatedDeflateData) ∧ z'.failed = true ∧ ∃ bytes, z'.output = outWith o bytes 0 ∧
        OutG base' 0 .empty [(Q, 5800)] E (fun _ => True) bytes .empty mem) ∨
    (2 ≤ (data ++ piece).size ∧ HdrOk (data ++ piece)[0]!.toNat (data ++ piece)[1]!.toNat ∧
      PieceOut .Zlib data piece 0 Q (withWin o (Int32.ofNat (hdrWin (data ++ piece) W))) base' 0 mx
        (hdrWin (data ++ piece) W) .empty E
        (fun more => Zlib.Resume.rest ⟨data ++ more, hdrWin (data ++ piece) W⟩ ⟨16, .empty⟩) .empty 0 .empty (r, z')
        mem)

/-- `decode_piece` on a zlib stream `PausedH` reads its header from what it
kept and `piece`, the slice's bytes from `at`, as `PieceOutH` says. -/
theorem decode_piece_header {data piece : ByteArray} {Q : Nat} {o : Output} {base mx Lc W F : Nat}
    {E : List (Nat × Nat)} {z : IS} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!) (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30)
    (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size) (hn0 : 0 < piece.size) (hn : (data ++ piece).size < 2 ^ 30)
    (oq : Outq o .empty 0 mx W) (hroom : base + 8 * 273 + 1024 + wide (data ++ piece).size < 2 ^ 32)
    (hmem : base + wide (data ++ piece).size + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ piece).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F)
    (hc : CapOk (Zlib.Resume.rest ⟨data ++ piece, hdrWin (data ++ piece) W⟩ ⟨16, .empty⟩) 0 Lc) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (PausedH data Q o base W E z)
      (PieceOutH data piece Q o (base + wide (data ++ piece).size) mx W E) := by
  intro mem ⟨bytes, hds2, hU, hfz, hpart, hwin, hW, hout, hck, htot, hblk, hB, hho, hbits, hfx, hO⟩
  have hsz : (data ++ piece).size = data.size + piece.size := ByteArray.size_append
  have hnn : data.size + piece.size = (data ++ piece).size - 0 := by omega
  obtain ⟨p, mem1, mem2, mem3, e1, e2, e3, hO3, hH3, hap, hp32, hc3, hsz3, hQ3⟩ :=
    piece_fill F (by simp) hO (fun _ _ _ _ _ => trivial) z.unread data piece hU r a0 b0 «at» hd
      hab hb0 hs hr hn0 (by omega) (Nat.lt_trans (by decide) hFo)
      (by simp only [ByteArray.size_empty, Nat.zero_add, ← hsz]; exact hroom)
  rw [hnn] at e1 e2 e3 hO3 hap hp32
  simp only [«core:deflate/core:deflate/InflateStream::decode_piece»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hU.hu, pure_bind, input_slice, i32_add,
    i32_lit]
  rw [hnn, bind_ok _ _ _ _ _ _ e1]
  rw [bind_ok _ _ _ _ _ _ e2]
  rw [bind_ok _ _ _ _ _ _ e3]
  simp only [«core:linear/core:linear/LinearArray<u8>::len», pure_bind, Bool.not_false, ↓reduceIte]
  have hpQ : p ≠ Q := by omega
  have hB' : Base { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - 0) } (data ++ piece) 0 Q :=
    ⟨hB.hc, hB.hm, rfl, ⟨hB.ha.hl, hB.ha.hw⟩⟩
  have hH3' : Kept (data ++ piece) 0 p Q { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - 0) }
      mem3 := ⟨piece_zero.mpr hH3, fun hf => absurd (show z.state.fixed = true from hf) (by rw [hfx]; decide)⟩
  have hdrop : ∀ {mem4 : Mem} {bytes' : TranslatedInflateReserve.Arr} {Fr : Mem → Prop},
      OutG (base + wide ((data ++ piece).size - 0)) 0 .empty (blks p ((data ++ piece).size - 0) Q) E Fr bytes' .empty
        mem4 →
      ∃ mem5, «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
          { ptr := Int32.ofNat p, bytes := Int32.ofNat ((data ++ piece).size - 0) } mem4 F = .ok ((), mem5) ∧
        OutG (base + wide ((data ++ piece).size - 0)) 0 .empty [(Q, 5800)] E (fun _ => True) bytes' .empty mem5 :=
    fun h => by
      obtain ⟨mem5, e, h5, -⟩ := OutG.drop F (by simp) (OutG.imp h fun _ => trivial) (fun _ _ _ _ _ => trivial) hpQ
      exact ⟨mem5, e, h5⟩
  by_cases hsh : (data ++ piece).size < 2
  · refine Reaches.bind (decode_parts_header_short (D := data ++ piece)
      { z with state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - 0) } } hfz hpart rfl
      (by rw [Nat.sub_zero]) hsh (by omega)) ?_ mem3 (OutG.imp hO3 fun _ => hH3)
    rintro _ mem4 ⟨hO4, rfl⟩
    have hRet := to_list_of_returns (input := linAt p ((data ++ piece).size - 0)) (Pi := p) (data := data ++ piece)
      (F := F) rfl rfl (by omega) (by omega) (a := 0) (b := (data ++ piece).size - 0) (Nat.zero_le _) (by omega)
      (by omega) (by omega)
    obtain ⟨mem5, e5, hO5⟩ := hdrop hO4
    simp only [show (0 : Int32) = Int32.ofNat 0 from rfl]
    rw [bind_ok _ _ _ _ _ _ (hRet mem4 (OutG.fr hO4)), bind_ok _ _ _ _ _ _ e5]
    refine ⟨_, _, rfl, .inl ⟨hsh, rfl, bytes, hsh, ?_, hfz, hpart, hwin, hW, hout, hck, htot, hblk, hB', hho, hbits,
      hfx, hO5⟩⟩
    rw [Nat.sub_zero, Nat.sub_zero, ByteArray.extract_zero_size]
    exact holds_self _
  have h2 : 2 ≤ (data ++ piece).size := by omega
  refine Reaches.bind (decode_parts_header (Loop.piece hp32 hpQ oq hmem hFd hFo) hc
    { z with state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - 0) } }
    hfz hpart rfl hB' hho hbits hfx hblk hwin hW
    h2 (by omega) hout hck htot hFo) ?_ mem3 (OutG.imp hO3 fun _ => hH3')
  intro a
  by_cases hh : HdrOk (data ++ piece)[0]!.toNat (data ++ piece)[1]!.toNat
  · have hrun : (fun more => Zlib.Resume.rest ⟨data ++ piece ++ more, hdrWin (data ++ piece) W⟩ ⟨16, .empty⟩) =
        fun more => Zlib.Resume.rest ⟨data ++ (piece ++ more), hdrWin (data ++ piece) W⟩ ⟨16, .empty⟩ :=
      funext fun _ => by rw [ByteArray.append_assoc]
    refine (piece_tail (c := 0) (o := withWin o (Int32.ofNat (hdrWin (data ++ piece) W)))
      (base := base + wide (data ++ piece).size) (s := 0) (mx := mx) (w := hdrWin (data ++ piece) W) (pre := .empty)
      (E := E) (run0 := fun m => Zlib.Resume.rest ⟨data ++ m, hdrWin (data ++ piece) W⟩ ⟨16, .empty⟩) (X := .empty)
      (t := 0) (out := .empty)
      { (zlibOpened { z with state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - 0) } }
          (hdrWin (data ++ piece) W)) with part := .Body }
      hfz rfl (Nat.zero_le _) (by omega) (Nat.le_refl 0) hpQ hFo
      (fun x s' hx y => ?_) a).mono
      (fun mem h => hrun ▸ h.1 hh) (fun r mem h => ?_)
    · have := Zlib.Resume.rest_ext.ok (more := y) hx
      rwa [ByteArray.append_assoc] at this
    · obtain ⟨r, z'⟩ := r
      exact .inr (.inr ⟨h2, hh, h⟩)
  · rintro mem4 ⟨-, hbad⟩
    obtain ⟨e, rfl, hne, hO4⟩ := hbad hh
    obtain ⟨mem5, e5, hO5⟩ := hdrop hO4
    cases e <;> first
      | exact absurd rfl hne
      | (dsimp only; rw [bind_ok _ _ _ _ _ _ e5]
         exact ⟨_, _, rfl, .inr (.inl ⟨h2, hh, ⟨_, rfl, hne⟩, rfl, bytes, hout, hO5⟩)⟩)

/-- `decode_piece` on a zlib stream or a gzip member paused in its trailer reads
the rest of the trailer from `piece`, the slice's bytes from `at`, the spec's
run ended. -/
theorem decode_piece_trailer {fmt : «core:deflate/Format»} {data piece : ByteArray} {c Q : Nat} {o : Output}
    {base s mx w F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} {z : IS}
    (r : Array UInt8) (a0 b0 «at» : Nat) (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!)
    (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30) (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size)
    (hn0 : 0 < piece.size) (hn : (data ++ piece).size - c < 2 ^ 30) (hpre : pre.size ≤ s)
    (hroom : base + 8 * (s + out.size + 273) + 1024 + wide ((data ++ piece).size - c) < 2 ^ 32) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (PausedT fmt data c Q o base s mx pre E run0 X t out z)
      (PieceOut fmt data piece c Q o (base + wide ((data ++ piece).size - c)) s mx w pre E run0 X t out) := by
  intro mem ⟨pos, bytes, hpc, hrun, hcd, hsh, hU, hz, hfz, hpart, hout, hck, htot, hsmx, hcodes, hmv, hO⟩
  have hsz : (data ++ piece).size = data.size + piece.size := ByteArray.size_append
  have husz : (data.extract c data.size).size = data.size - c := by simp
  have hnn : (data.extract c data.size).size + piece.size = (data ++ piece).size - c := by omega
  obtain ⟨p, mem1, mem2, mem3, e1, e2, e3, hO3, hH3, hap, hp32, -, -, -⟩ :=
    piece_fill F hpre hO (fun _ _ _ _ _ => trivial) z.unread (data.extract c data.size) piece hU r a0 b0 «at» hd
      hab hb0 hs hr hn0 (by rw [hnn]; omega) (Nat.lt_trans (by decide) hFo) (by rw [hnn]; exact hroom)
  rw [hnn] at e1 e2 e3 hO3 hap hp32
  rw [husz] at e2 e3
  rw [← extract_tail_append data piece c hcd] at hH3
  simp only [«core:deflate/core:deflate/InflateStream::decode_piece»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hU.hu, husz, pure_bind, input_slice, i32_add,
    i32_lit]
  rw [show data.size - c + piece.size = (data ++ piece).size - c by omega, bind_ok _ _ _ _ _ _ e1]
  rw [bind_ok _ _ _ _ _ _ e2]
  rw [bind_ok _ _ _ _ _ _ e3]
  simp only [«core:linear/core:linear/LinearArray<u8>::len», pure_bind, Bool.not_false, ↓reduceIte]
  have hpQ : p ≠ Q := by omega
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
  refine Reaches.bind (decode_parts_trailer (input := linAt p ((data ++ piece).size - c))
    (D := (data ++ piece).extract c (data ++ piece).size) (Pi := p) rfl (by rw [hDs])
    { z with state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } } hzl hpart
    (q := 0) rfl (by rw [hDs]) (Nat.zero_le _) (by rw [hDs]; omega) (by omega)
    (P := fun m => OutG (base + wide ((data ++ piece).size - c)) s pre (blks p ((data ++ piece).size - c) Q) E
      (fun _ => True) bytes out m ∧ Holds p ((data ++ piece).extract c (data ++ piece).size) 0
        ((data ++ piece).extract c (data ++ piece).size).size m) (fun _ h => h.2)) ?_ mem3 ⟨hO3, hH3⟩
  rintro ⟨_ | e, z'⟩ mem4 ⟨⟨hO4, hH4⟩, hT⟩
  · obtain ⟨h4, hck2, rfl⟩ := hT
    dsimp only at h4 hck2
    rw [hfz, hDs] at h4
    rw [hck, htot, hfz, hq0 (by omega) (Nat.le_refl _)] at hck2
    obtain ⟨mem5, hdrop, hO5, -, -, -⟩ :=
      OutG.drop F hpre (OutG.imp hO4 fun _ => trivial) (fun _ _ _ _ _ => trivial) hpQ
    simp only [Builtin.array_len, pure_bind,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<u8>>::from»]
    rw [bind_ok _ _ _ _ _ _ hdrop]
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
      obtain ⟨mem5, hdrop, hO5, -, -, -⟩ :=
        OutG.drop F hpre (OutG.imp hO4 fun _ => trivial) (fun _ _ _ _ _ => trivial) hpQ
      rw [hoe] at hO5 hsmx
      cases e <;> first
        | exact absurd hck2 (trRes_ne _ _ _ _ _)
        | (simp only [skip]
           rw [bind_ok _ _ _ _ _ _ hdrop]
           exact ⟨_, _, rfl, .inr ⟨pos, .empty, hrun', hsmx, hz, by rw [hpc]; omega,
             by rw [hpc, ← hXe, ← hte]; exact hck2⟩, rfl, bytes, .empty, by rw [ByteArray.append_empty]; exact hout,
             hO5⟩)
    · dsimp only at hsh'
      rw [hfz, hDs] at hsh'
      obtain ⟨mem5, hdrop, hO5, -, -, -⟩ :=
        OutG.drop F hpre (OutG.imp hO4 fun _ => trivial) (fun _ _ _ _ _ => trivial) hpQ
      have hRet := to_list_of_returns (input := linAt p ((data ++ piece).size - c)) (Pi := p)
        (data := (data ++ piece).extract c (data ++ piece).size) (F := F) rfl (by rw [hDs]) (Nat.le_refl _)
        (by omega) (a := 0) (b := (data ++ piece).size - c) (Nat.zero_le _) (by omega) (by omega) (by omega)
      dsimp only
      rw [show (0 : Int32) = Int32.ofNat 0 from rfl, bind_ok _ _ _ _ _ _ (hRet mem4 hH4), bind_ok _ _ _ _ _ _ hdrop]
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
          hmv, hO5⟩)⟩⟩

/-- A stream between two pieces of input, paused in its body or its trailer. -/
def Live (fmt : «core:deflate/Format») (data : ByteArray) (c Q : Nat) (o : Output) (base s mx w : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (z : IS)
    (mem : Mem) : Prop :=
  Paused fmt data c Q o base s mx w pre E run0 X t out z mem ∨ PausedT fmt data c Q o base s mx pre E run0 X t out z mem

section Live
variable {fmt : «core:deflate/Format»} {data : ByteArray} {c Q : Nat} {o : Output} {base s mx w : Nat}
  {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32} {out : ByteArray} {z : IS}
  {mem : Mem}

/-- `decode_piece` on a stream `Live` between pieces decodes `piece`, the
slice's bytes from `at`, as the spec goes on through it. -/
theorem decode_piece_live {piece : ByteArray} {Lc F : Nat} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!)
    (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30) (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size)
    (hn0 : 0 < piece.size) (hn : (data ++ piece).size - c < 2 ^ 30) (hpre : pre.size ≤ s) (oq : Outq o pre s mx w)
    (hroom : base + 8 * (s + out.size + 273) + 1024 + wide ((data ++ piece).size - c) < 2 ^ 32)
    (hmem : base + wide ((data ++ piece).size - c) + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ piece).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) (hc : CapOk (run0 piece) s Lc) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (Live fmt data c Q o base s mx w pre E run0 X t out z)
      (PieceOut fmt data piece c Q o (base + wide ((data ++ piece).size - c)) s mx w pre E run0 X t out) := by
  rintro mem (h | h)
  · exact decode_piece_body r a0 b0 «at» hd hab hb0 hs hr hn0 hn hpre oq hroom hmem hFd hFo hc mem h
  · exact decode_piece_trailer r a0 b0 «at» hd hab hb0 hs hr hn0 hn hpre hroom hFo mem h

theorem Live.bound (h : Live fmt data c Q o base s mx w pre E run0 X t out z mem) : s + out.size ≤ mx := by
  rcases h with ⟨_, _, _, _, _, _, _, _, _, _, _, h, -⟩ | ⟨_, _, _, _, _, _, _, _, _, _, _, _, _, h, -⟩ <;> exact h

theorem Live.outG (h : Live fmt data c Q o base s mx w pre E run0 X t out z mem) :
    ∃ bytes, z.output = outWith o bytes (s + out.size) ∧
      OutG base s pre [(Q, 5800)] E (fun _ => True) bytes out mem := by
  rcases h with ⟨_, bytes, _, _, _, _, _, _, h1, _, _, _, _, h2, -⟩ |
    ⟨_, bytes, _, _, _, _, _, _, _, _, h1, _, _, _, _, _, h2⟩ <;> exact ⟨bytes, h1, h2⟩

/-- From a live stream, the run on more input writes what the run on less
writes, and more. -/
theorem Live.prefix (h : Live fmt data c Q o base s mx w pre E run0 X t out z mem) (x y : ByteArray) :
    ∃ z, (Zlib.Result.state (run0 (x ++ y))).out = (Zlib.Result.state (run0 x)).out ++ z := by
  rcases h with ⟨_, _, _, _, _, _, _, _, _, _, _, _, hS, -⟩ | ⟨_, _, _, hr, -⟩
  · exact hS.prefix x y
  · exact ⟨.empty, by rw [hr, hr, ByteArray.append_empty]⟩

/-- From a live stream, the run writes what was written before it, and more. -/
theorem Live.out_le (h : Live fmt data c Q o base s mx w pre E run0 X t out z mem) (x : ByteArray) :
    out.size ≤ (Zlib.Result.state (run0 x)).out.size := by
  rcases h with ⟨_, _, _, _, _, _, _, _, _, _, _, _, hS, -⟩ | ⟨_, _, _, hr, -⟩
  · exact hS.out_le x
  · rw [hr]; exact Nat.le_refl _

/-- A raw stream is live only in its body. -/
theorem Live.raw (h : Live .Raw data c Q o base s mx w pre E run0 X t out z mem) :
    Paused .Raw data c Q o base s mx w pre E run0 X t out z mem := by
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
