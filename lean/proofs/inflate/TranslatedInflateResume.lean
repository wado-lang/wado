import TranslatedInflateGzip

/-!
# `InflateStream::decode_parts` resumes a stream on a piece of input

A zlib stream or a gzip member resumed in its body decodes on as a raw stream
does, then reads its trailer from the same piece. The trailer reads whole,
fails its check, or is cut short, and a stream resumed in its trailer reads it
the same way.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes TranslatedLinear TranslatedInflateBlocks
  TranslatedInflateCopy TranslatedInflateReserve TranslatedInflateGrow TranslatedInflateFast TranslatedInflateNew
  TranslatedInflateStream

namespace TranslatedInflateResume

/-- The bytes a stream of format `fmt` takes past its blocks. -/
def trLen : Fmt → Nat
  | .Raw => 0
  | .Zlib => 4
  | .Gzip => 8

/-- What `check_trailer` finds of a whole trailer at byte `q` of `D`, for the
checksum `c` and the count `t` of what the blocks wrote. -/
def trRes : Fmt → ByteArray → Nat → UInt32 → UInt32 → RU
  | .Raw, _, _, _, _ => .Ok
  | .Zlib, D, q, c, _ => if c != UInt32.ofNat (u32v D q) then .Err .Adler32Mismatch else .Ok
  | .Gzip, D, q, c, t => if c != UInt32.ofNat (lev D q 4) then .Err .Crc32Mismatch
      else if t != UInt32.ofNat (lev D (q + 4) 4) then .Err .IsizeMismatch else .Ok

/-- A whole trailer never fails for want of input. -/
theorem trRes_ne (fmt : Fmt) (D : ByteArray) (q : Nat) (c t : UInt32) :
    trRes fmt D q c t ≠ .Err .TruncatedDeflateData := by
  cases fmt <;> simp only [trRes] <;> (repeat' split) <;> nofun

/-- `check_trailer` on a zlib stream or a gzip member at `q`: the trailer read
as `trRes` says where it is all in the input. -/
theorem check_trailer_eq {input : Input} {data : ByteArray} {Pi F : Nat} (hpi : input.block.ptr = Int32.ofNat Pi)
    (hil : input.len = Int32.ofNat data.size) (z : IS) {q : Nat} (hf : z.format ≠ .Raw)
    (hn : z.state.next = Int32.ofNat q) (he : z.state.«end» = Int32.ofNat data.size) (hq : q ≤ data.size)
    (hds : data.size < 2 ^ 31) :
    ∃ r, Returns F («core:deflate/core:deflate/InflateStream::check_trailer» z input) r (Holds Pi data 0 data.size) ∧
      (q + trLen z.format ≤ data.size →
        r = (trRes z.format data q z.checksum z.total, skip z (Int32.ofNat (trLen z.format)))) ∧
      (data.size < q + trLen z.format → r = (.Err .TruncatedDeflateData, z)) := by
  cases hz : z.format with
  | Raw => exact absurd hz hf
  | Zlib => exact check_trailer_zlib (F := F) hpi hil z hz hn he hq hds
  | Gzip => exact TranslatedInflateGzip.check_trailer_gzip (F := F) hpi hil z hz hn he hq hds

/-- How `check_trailer` leaves the zlib stream or gzip member `z`, its trailer
due at byte `q` of the buffer `D`: past it where it checks, failed where it
does not, and as it was where `D` ends first. -/
def TrailerRes (D : ByteArray) (q : Nat) (z : IS) : RU × IS → Prop
  | (.Ok, z') => q + trLen z.format ≤ D.size ∧ trRes z.format D q z.checksum z.total = .Ok ∧
      z' = { skip z (Int32.ofNat (trLen z.format)) with part := .End }
  | (.Err e, z') => (q + trLen z.format ≤ D.size ∧ trRes z.format D q z.checksum z.total = .Err e ∧
      z' = skip z (Int32.ofNat (trLen z.format))) ∨ (D.size < q + trLen z.format ∧ e = .TruncatedDeflateData ∧ z' = z)

/-- `decode_parts`' loop on a zlib stream or a gzip member in its trailer, as
`TrailerRes` says, the memory as it was. -/
theorem trailer_loop {input : Input} {D : ByteArray} {Pi G F : Nat} (hpi : input.block.ptr = Int32.ofNat Pi)
    (hil : input.len = Int32.ofNat D.size) (z : IS) {q : Nat} (hf : z.format ≠ .Raw) (hpart : z.part = .Trailer)
    (hn : z.state.next = Int32.ofNat q) (he : z.state.«end» = Int32.ofNat D.size) (hq : q ≤ D.size)
    (hds : D.size < 2 ^ 31) (hG : 2 ≤ G) {P : Mem → Prop} (hP : ∀ m, P m → Holds Pi D 0 D.size m) (r : RU) :
    Reaches F (loopN (parts input) G (z, r)) P (fun x mem => x.1 = 1 ∧ P mem ∧ TrailerRes D q z (x.2.2, x.2.1)) := by
  obtain ⟨r3, hy3, hok3, hsh3⟩ := check_trailer_eq (F := F) hpi hil z hf hn he hq hds
  by_cases h4 : q + trLen z.format ≤ D.size
  · obtain rfl := hok3 h4
    rcases hc : trRes z.format D q z.checksum z.total with _ | e
    · rw [hc] at hy3
      refine loopN_step' (by omega)
        (S' := fun s' m => s' = ({ skip z (Int32.ofNat (trLen z.format)) with part := .End }, r) ∧ P m) ?_ ?_
      · rw [parts_trailer input z r hpart]
        exact Reaches.bind_returns hy3 hP (reaches_pure fun m hm => ⟨rfl, hm⟩)
      · rintro _ m ⟨rfl, hm⟩
        refine loop_end (P := fun x => x = m) (by omega) rfl (fun _ h => ?_) m rfl
        subst h
        exact ⟨rfl, hm, h4, hc, rfl⟩
    · rw [hc] at hy3
      refine loopN_step' (S' := fun _ _ => False) (by omega) ?_ fun _ _ h => h.elim
      rw [parts_trailer input z r hpart]
      exact Reaches.bind_returns hy3 hP (reaches_pure fun m hm => ⟨rfl, hm, .inl ⟨h4, hc, rfl⟩⟩)
  · obtain rfl := hsh3 (by omega)
    refine loopN_step' (S' := fun _ _ => False) (by omega) ?_ fun _ _ h => h.elim
    rw [parts_trailer input z r hpart]
    exact Reaches.bind_returns hy3 hP (reaches_pure fun m hm => ⟨rfl, hm, .inr ⟨by omega, rfl, rfl⟩⟩)

/-- `decode_parts` on a zlib stream or a gzip member in its trailer reads it as
`TrailerRes` says, the memory as it was. -/
theorem decode_parts_trailer {input : Input} {D : ByteArray} {Pi F : Nat} (hpi : input.block.ptr = Int32.ofNat Pi)
    (hil : input.len = Int32.ofNat D.size) (z : IS) {q : Nat} (hf : z.format ≠ .Raw) (hpart : z.part = .Trailer)
    (hn : z.state.next = Int32.ofNat q) (he : z.state.«end» = Int32.ofNat D.size) (hq : q ≤ D.size)
    (hds : D.size < 2 ^ 31) (hF : 2 ≤ F) {P : Mem → Prop} (hP : ∀ m, P m → Holds Pi D 0 D.size m) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_parts» z input) P
      (fun r mem => P mem ∧ TrailerRes D q z r) :=
  decode_parts_of ((trailer_loop hpi hil z hf hpart hn he hq hds hF hP default).mono (fun _ h => h)
    fun ⟨_, _, _⟩ _ ⟨h1, hm, hT⟩ => ⟨h1, hm, hT⟩)

/-- How `decode_parts` leaves a zlib stream or a gzip member it resumes in the
body, for `B` how `decode_body` leaves it and `D` the buffer: failed as
`decode_body` fails, or with the blocks ended at byte `q` and the trailer read
there as `TrailerRes` says. -/
def TrailedFrom (D : ByteArray) (B : RU × IS → Mem → Prop) (r : RU × IS) (mem : Mem) : Prop :=
  (r.1 ≠ .Ok ∧ B r mem) ∨ ∃ z' q, B (.Ok, z') mem ∧ z'.state.next = Int32.ofNat q ∧ q ≤ D.size ∧
    TrailerRes D q { z' with part := .Trailer } r

/-- `decode_parts`' loop, with fuel `G` left, on a zlib stream or a gzip member
`z` stopped in its body as `decode_body_resumes` takes it: it decodes on as
that does, then reads the trailer from the same piece. -/
theorem trailed_resumes_loop {input : Input} {data : ByteArray} {a Pi mi Q : Nat} {o : Output}
    {base s mx Lc w F : Nat} {pre : ByteArray} {E : List (Nat × Nat)}
    (L : Loop input data a Pi mi Q o base s mx Lc w F pre)
    (R : Zlib.Result Unit) (hc : CapOk R s Lc) {st : St} {pos b : Nat} {out : ByteArray} {bytes : Arr} {k : Dec Unit}
    (z : IS) (X : ByteArray) (t : UInt32) (hfmt : z.format ≠ .Raw) (hpart : z.part = .Body) (hst : z.state = st)
    (hout : z.output = outWith o bytes (s + out.size)) (hseek : st = seekIn st data a pos b) (hB : Base st data a Q)
    (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b) (hb : b < 8) (hs : s + out.size ≤ mx)
    (hR : k ⟨data, w⟩ ⟨pos, out⟩ = R) (hck : z.checksum = chkOf z.format X) (htot : z.total = t) (hFo : 2 ^ 31 < F)
    (G : Nat) (hG : 3 ≤ G) :
    Reaches F (loopN (parts input) G (z, default))
      (fun mem => OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem ∧
        Cont st Q mem pos b z.block z.last_block k)
      (fun r mem => r.1 = 1 ∧ TrailedFrom (data.extract a data.size)
        (BodyFrom data a Pi mi Q z o base s mx w pre E R (fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩) out X t)
        (r.2.2, r.2.1) mem) := by
  refine (loopN_step' (by omega)
    (S' := fun s' mem => ∃ z', s' = ({ z' with part := if z'.format == .Raw then .End else .Trailer }, default) ∧
      BodyFrom data a Pi mi Q z o base s mx w pre E R (fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩) out X t (.Ok, z')
        mem) ?_ ?_)
  · rw [parts_body input z default hpart]
    refine Reaches.bind (decode_body_resumes L R hc z X t hst hout hseek hB hf hlo hb hs hR hck htot hFo) ?_
    rintro ⟨_ | e, z'⟩ mem hD
    · exact ⟨_, mem, rfl, _, rfl, hD⟩
    · exact ⟨_, mem, rfl, rfl, .inl ⟨nofun, hD⟩⟩
  · rintro ⟨z1, r1⟩ mem ⟨z', hz, hD⟩
    simp only [Prod.mk.injEq] at hz
    obtain ⟨rfl, rfl⟩ := hz
    have hD' := hD
    obtain ⟨st0, pos', b', bytes', y, -, -, hB', hf', -, -, hz', hO⟩ := hD
    have hzf : z'.format ≠ .Raw := by rw [hz']; exact hfmt
    have hif : ({ z' with part := if z'.format == .Raw then .End else .Trailer } : IS) =
        { z' with part := .Trailer } := by
      cases h : z'.format
      · exact absurd h hzf
      all_goals rfl
    rw [hif]
    have hsz : (data.extract a data.size).size = data.size - a := by simp
    have hq : (pos' + 7) / 8 * 8 / 8 - a ≤ (data.extract a data.size).size := by
      obtain ⟨-, -, h2, -⟩ := hf'; rw [hsz]; omega
    have hn : z'.state.next = Int32.ofNat ((pos' + 7) / 8 * 8 / 8 - a) := by
      rw [hz']; simp only [withB, seekIn, Nat.add_zero]
    have he : z'.state.«end» = Int32.ofNat (data.extract a data.size).size := by
      rw [hz', hsz]; exact hB'.he
    refine (trailer_loop (D := data.extract a data.size) L.hpi (by rw [hsz]; exact L.hil)
      { z' with part := .Trailer } hzf rfl hn he hq (by rw [hsz]; obtain ⟨h0, -⟩ := hf'; exact h0) (by omega)
      (P := fun m => m = mem) (fun m h => h ▸ (OutG.fr hO).1) default).mono (fun _ h => h)
      (fun ⟨_, _, _⟩ m ⟨h1, hm, hT⟩ => ⟨h1, .inr ⟨z', _, hm ▸ hD', hn, hq, hT⟩⟩) mem rfl

/-- `decode_parts`, on a zlib stream or a gzip member `z` stopped in its body
as `decode_body_resumes` takes it, decodes on as that does, then reads the
trailer from the same piece. -/
theorem decode_parts_trailed_resumes {input : Input} {data : ByteArray} {a Pi mi Q : Nat} {o : Output}
    {base s mx Lc w F : Nat} {pre : ByteArray} {E : List (Nat × Nat)}
    (L : Loop input data a Pi mi Q o base s mx Lc w F pre)
    (R : Zlib.Result Unit) (hc : CapOk R s Lc) {st : St} {pos b : Nat} {out : ByteArray} {bytes : Arr} {k : Dec Unit}
    (z : IS) (X : ByteArray) (t : UInt32) (hfmt : z.format ≠ .Raw) (hpart : z.part = .Body) (hst : z.state = st)
    (hout : z.output = outWith o bytes (s + out.size)) (hseek : st = seekIn st data a pos b) (hB : Base st data a Q)
    (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b) (hb : b < 8) (hs : s + out.size ≤ mx)
    (hR : k ⟨data, w⟩ ⟨pos, out⟩ = R) (hck : z.checksum = chkOf z.format X) (htot : z.total = t) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_parts» z input)
      (fun mem => OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem ∧
        Cont st Q mem pos b z.block z.last_block k)
      (TrailedFrom (data.extract a data.size)
        (BodyFrom data a Pi mi Q z o base s mx w pre E R (fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩) out X t)) :=
  decode_parts_of (trailed_resumes_loop L R hc z X t hfmt hpart hst hout hseek hB hf hlo hb hs hR hck htot hFo F
    (by omega))

/-- A trailer read from a buffer that starts at byte `c` of `data`. -/
theorem u32v_extract (data : ByteArray) {c q e : Nat} (hcq : c ≤ q) (hq : q + 4 ≤ e) (he : e ≤ data.size) :
    u32v (data.extract c e) (q - c) = u32v data q := by
  have hs : (data.extract c e).size = e - c := by simp; omega
  simp only [u32v]
  rw [extract_get! data c e _ (by omega), extract_get! data c e _ (by omega), extract_get! data c e _ (by omega),
    extract_get! data c e _ (by omega), show c + (q - c) = q by omega, show c + (q - c + 1) = q + 1 by omega,
    show c + (q - c + 2) = q + 2 by omega, show c + (q - c + 3) = q + 3 by omega]

/-- Bytes read from a buffer that starts at byte `c` of `data`. -/
theorem lev_extract (data : ByteArray) {c q e n : Nat} (hcq : c ≤ q) (hq : q + n ≤ e) (he : e ≤ data.size) :
    lev (data.extract c e) (q - c) n = lev data q n :=
  digits_congr 8 _ _ n fun i hi => by
    rw [extract_get! data c e _ (by simp; omega), show c + (q - c + i) = q + i by omega]

/-- A trailer read from a buffer that starts at byte `c` of `data`. -/
theorem trRes_extract (fmt : Fmt) (data : ByteArray) {c q e : Nat} (hcq : c ≤ q) (hq : q + trLen fmt ≤ e)
    (he : e ≤ data.size) (ck t : UInt32) : trRes fmt (data.extract c e) (q - c) ck t = trRes fmt data q ck t := by
  cases fmt with
  | Raw => rfl
  | Zlib => simp only [trRes, u32v_extract data hcq hq he]
  | Gzip =>
    simp only [trLen] at hq
    simp only [trRes, lev_extract data hcq (show q + 4 ≤ e by omega) he,
      show q - c + 4 = q + 4 - c by omega, lev_extract data (show c ≤ q + 4 by omega) (show q + 4 + 4 ≤ e by omega) he]

/-- How `decode_parts` leaves a stream it resumes in the body, for `B` how
`decode_body` leaves it and `D` the buffer: failed as `decode_body` fails, or
with the blocks ended, a raw stream past its end and any other past its trailer
as `TrailerRes` reads it. -/
def PartsFrom (fmt : Fmt) (D : ByteArray) (B : RU × IS → Mem → Prop) (r : RU × IS) (mem : Mem) : Prop :=
  (r.1 ≠ .Ok ∧ B r mem) ∨ ∃ z', B (.Ok, z') mem ∧
    ((fmt = .Raw ∧ r = (.Ok, { z' with part := .End })) ∨
      fmt ≠ .Raw ∧ ∃ q, z'.state.next = Int32.ofNat q ∧ q ≤ D.size ∧ TrailerRes D q { z' with part := .Trailer } r)

/-- `decode_parts`, on a stream `z` stopped in its body as
`decode_body_resumes` takes it, decodes on as `PartsFrom` says. -/
theorem decode_parts_body_resumes {input : Input} {data : ByteArray} {a Pi mi Q : Nat} {o : Output}
    {base s mx Lc w F : Nat} {pre : ByteArray} {E : List (Nat × Nat)}
    (L : Loop input data a Pi mi Q o base s mx Lc w F pre)
    (R : Zlib.Result Unit) (hc : CapOk R s Lc) {st : St} {pos b : Nat} {out : ByteArray} {bytes : Arr} {k : Dec Unit}
    (z : IS) (X : ByteArray) (t : UInt32) (hpart : z.part = .Body)
    (hst : z.state = st) (hout : z.output = outWith o bytes (s + out.size)) (hseek : st = seekIn st data a pos b)
    (hB : Base st data a Q) (hf : FitsIn data a pos b) (hlo : 8 * a ≤ pos + b) (hb : b < 8)
    (hs : s + out.size ≤ mx) (hR : k ⟨data, w⟩ ⟨pos, out⟩ = R) (hck : z.checksum = chkOf z.format X)
    (htot : z.total = t) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_parts» z input)
      (fun mem => OutG base s pre (blks Pi mi Q) E (Kept data a Pi Q st) bytes out mem ∧
        Cont st Q mem pos b z.block z.last_block k)
      (PartsFrom z.format (data.extract a data.size)
        (BodyFrom data a Pi mi Q z o base s mx w pre E R (fun more => k ⟨data ++ more, w⟩ ⟨pos, out⟩) out X t)) := by
  by_cases hfmt : z.format = .Raw
  · refine (decode_parts_raw_resumes L R hc z X t hfmt hpart hst hout hseek hB hf hlo hb hs hR hck htot hFo).mono
      (fun _ h => h) ?_
    rintro ⟨_ | e, z'⟩ mem h
    · obtain ⟨z'', rfl, hD⟩ := h
      exact .inr ⟨z'', hD, .inl ⟨hfmt, rfl⟩⟩
    · exact .inl ⟨nofun, h⟩
  · refine (decode_parts_trailed_resumes L R hc z X t hfmt hpart hst hout hseek hB hf hlo hb hs hR hck htot hFo).mono
      (fun _ h => h) ?_
    rintro r mem (h | ⟨z', q, hD, hn, hq, hT⟩)
    · exact .inl h
    · exact .inr ⟨z', hD, .inr ⟨hfmt, q, hn, hq, hT⟩⟩

/-- `decode_parts` on a zlib stream or a gzip member before its header, on a
buffer `D` short of a zlib header's two bytes, pauses as it was, the memory as
it was. -/
theorem decode_parts_header_short {input : Input} {D : ByteArray} {F : Nat} (z : IS) (hfmt : z.format ≠ .Raw)
    (hpart : z.part = .Header)
    (hn : z.state.next = 0) (he : z.state.«end» = Int32.ofNat D.size) (hs : D.size < 2) (hF : 1 ≤ F)
    {P : Mem → Prop} :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_parts» z input) P
      (fun r mem => P mem ∧ r = (.Err .TruncatedDeflateData, z)) := by
  refine decode_parts_of (loopN_step' (S' := fun _ _ => False) hF ?_ fun _ _ h => h.elim)
  rw [parts_header input z default hpart]
  cases hf : z.format with
  | Raw => exact absurd hf hfmt
  | Zlib =>
    have hfz : (z.format == .Zlib) = true := by rw [hf]; rfl
    simp only [«core:deflate/core:deflate/InflateStream::read_header», hfz, ↓reduceIte,
      take_u16_short (input := input) z (t := 0) hn he (Nat.zero_le _) hs (by omega), pure_bind,
      nextPart]
    exact reaches_pure fun mem hm => ⟨rfl, hm, rfl⟩
  | Gzip =>
    have hfz : (z.format == .Zlib) = false := by rw [hf]; rfl
    simp only [«core:deflate/core:deflate/InflateStream::read_header», hfz, Bool.false_eq_true, ↓reduceIte,
      take_u32_short (input := input) z (t := 0) hn he (Nat.zero_le _) (by omega) (by omega), pure_bind,
      nextPart]
    exact reaches_pure fun mem hm => ⟨rfl, hm, rfl⟩

/-- The window a zlib stream that allows `W` keeps once it reads the header
`D` starts with: the fewer of `W` and what the header declares. -/
def hdrWin (D : ByteArray) (W : Nat) : Nat := min (2 ^ (D[0]!.toNat / 16 + 8)) W

theorem seekIn_header (st : St) (D : ByteArray) (hn : st.next = 0) (hh : st.hold = 0) (hb : st.bits = 0) :
    ({ st with next := st.next + 2 } : St) = seekIn { st with next := st.next + 2 } D 0 16 0 := by
  cases st
  simp only at hn hh hb
  subst hn hh hb
  simp only [seekIn, seek, lsb]
  rfl

/-- `decode_parts` on a zlib stream before its header, on a buffer `D` that
holds the header whole: past a header the spec reads, on into the body as
`PartsFrom` says, with the window `hdrWin`; and failed on any other, past it. -/
theorem decode_parts_header {input : Input} {D : ByteArray} {Pi mi Q : Nat} {o : Output} {base mx Lc W F : Nat}
    {E : List (Nat × Nat)} (L : Loop input D 0 Pi mi Q o base 0 mx Lc W F .empty)
    (hc : CapOk (Zlib.Resume.rest ⟨D, hdrWin D W⟩ ⟨16, .empty⟩) 0 Lc) {bytes : Arr} (z : IS)
    (hfmt : z.format = .Zlib) (hpart : z.part = .Header) (hn : z.state.next = 0) (hB : Base z.state D 0 Q)
    (hho : z.state.hold = 0) (hbits : z.state.bits = 0) (hfx : z.state.fixed = false) (hblk : z.block = .None)
    (hwin : z.window = Int32.ofNat W) (hW : W ≤ 32768)
    (h2 : 2 ≤ D.size) (hds : D.size < 2 ^ 31) (hout : z.output = outWith o bytes 0)
    (hck : z.checksum = chkOf .Zlib .empty) (htot : z.total = 0) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_parts» z input)
      (OutG base 0 .empty (blks Pi mi Q) E (Kept D 0 Pi Q z.state) bytes .empty)
      (fun r mem => (HdrOk D[0]!.toNat D[1]!.toNat → PartsFrom .Zlib (D.extract 0 D.size)
          (BodyFrom D 0 Pi mi Q { zlibOpened z (hdrWin D W) with part := .Body }
            (withWin o (Int32.ofNat (hdrWin D W))) base 0 mx (hdrWin D W) .empty E
            (Zlib.Resume.rest ⟨D, hdrWin D W⟩ ⟨16, .empty⟩)
            (fun more => Zlib.Resume.rest ⟨D ++ more, hdrWin D W⟩ ⟨16, .empty⟩) .empty .empty 0) r mem) ∧
        (¬ HdrOk D[0]!.toNat D[1]!.toNat → ∃ e, r = (.Err e, skip z 2) ∧ e ≠ .TruncatedDeflateData ∧
          OutG base 0 .empty (blks Pi mi Q) E (Kept D 0 Pi Q z.state) bytes .empty mem)) := by
  have hil : input.len = Int32.ofNat D.size := by rw [L.hil, Nat.sub_zero]
  have he : z.state.«end» = Int32.ofNat D.size := by rw [hB.he, Nat.sub_zero]
  obtain ⟨r0, hy, hok, hbad⟩ := read_header_zlib (F := F) (t := 0) L.hpi hil z hfmt hn he h2 hds hwin hW
  have hP : ∀ mem, OutG base 0 .empty (blks Pi mi Q) E (Kept D 0 Pi Q z.state) bytes .empty mem →
      Holds Pi D 0 D.size mem := fun _ h => Kept.whole (OutG.fr h)
  refine decode_parts_of (loopN_step' (by omega) (S' := fun s' mem => HdrOk D[0]!.toNat D[1]!.toNat ∧
    s' = ({ zlibOpened z (hdrWin D W) with part := .Body }, default) ∧
    OutG base 0 .empty (blks Pi mi Q) E (Kept D 0 Pi Q z.state) bytes .empty mem) ?_ ?_)
  · rw [parts_header input z default hpart]
    by_cases hh : HdrOk D[0]!.toNat D[1]!.toNat
    · obtain rfl := hok hh
      exact Reaches.bind_returns hy hP (reaches_pure fun mem hm => ⟨hh, rfl, hm⟩)
    · obtain ⟨e, rfl, hne⟩ := hbad hh
      exact Reaches.bind_returns hy hP
        (reaches_pure fun mem hm => ⟨rfl, fun h => absurd h hh, fun _ => ⟨e, rfl, hne, hm⟩⟩)
  · rintro _ mem ⟨hh, rfl, hO⟩
    refine (trailed_resumes_loop (loop_withWin L (Nat.min_le_right _ _))
      (Zlib.Resume.rest ⟨D, hdrWin D W⟩ ⟨16, .empty⟩) hc { zlibOpened z (hdrWin D W) with part := .Body } .empty 0
      (show z.format ≠ .Raw by rw [hfmt]; nofun) rfl rfl
      (by simp only [zlibOpened, skip, hout, outWith, withWin, hdrWin, ByteArray.size_empty, Nat.add_zero])
      (seekIn_header z.state D hn hho hbits) (hB.of rfl rfl rfl rfl rfl) ⟨by omega, rfl, by omega, by decide⟩
      (by omega) (by decide)
      (by simp) rfl (by show z.checksum = chkOf z.format _; rw [hck, hfmt]) htot hFo (F - 1) (by omega)).mono
      (fun _ h => h) ?_ mem ⟨OutG.imp hO fun h => ⟨h.1, fun hf => absurd (show z.state.fixed = true from hf)
        (by rw [hfx]; decide)⟩, by show Cont _ _ _ _ _ z.block _ _; rw [hblk]; rfl⟩
    rintro r mem ⟨h1, hz⟩
    refine ⟨h1, fun _ => ?_, fun h => absurd hh h⟩
    rcases hz with h | ⟨z', q, hD, hn', hq, hT⟩
    · exact .inl h
    · exact .inr ⟨z', hD, .inr ⟨nofun, q, hn', hq, hT⟩⟩

end TranslatedInflateResume
