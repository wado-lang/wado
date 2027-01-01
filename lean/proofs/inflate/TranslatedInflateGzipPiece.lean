import TranslatedInflateGzipParts

/-!
# `decode_piece` on a gzip member paused in its header

Between two pieces of input a gzip member short of its header is `PausedG`:
paused where the scan of all the input so far pauses, with the bytes from
there kept unread. `decode_piece` reads on from them and the new piece as the
scan of the two goes on (`decode_piece_gzip`): paused again, failed, or into
the body as `PieceOut` says.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateReserve TranslatedInflateGrow TranslatedInflateFast TranslatedInflateOutput
  TranslatedInflateStream TranslatedInflateResume TranslatedInflateGzip TranslatedInflateNew TranslatedInflatePiece
  TranslatedInflateDynamic TranslatedInflateGzipScan TranslatedInflateGzipParts

namespace TranslatedInflateGzipPiece

/-- Where the scan pauses, it pauses in a part it can count down. -/
theorem gloop_fits (D : ByteArray) (gp : GP) (p : Nat) (hf : gp.Fits) (hp : p ≤ D.size) {g : GP} {q : Nat}
    (h : gloop D gp p = .pause g q) : g.Fits := by
  rw [gloop_eq] at h
  match hg : gpass D gp p with
  | .inl r =>
    rw [hg] at h
    dsimp only at h
    subst h
    exact (gpass_fits hf hp).2 g q hg
  | .inr (g', q') =>
    rw [hg] at h
    exact gloop_fits D g' q' ((gpass_fits hf hp).1 _ _ hg) (gpass_le hp hg) h
termination_by rank gp
decreasing_by exact gpass_rank hg

/-- A gzip member that keeps no header, between two pieces of input, short of
its header: the scan of `data` pauses at byte `c` in part `gp`, the stream is
in that part with the bytes from `c` kept unread, no output yet, and no block
of input in the heap. -/
def PausedG (data : ByteArray) (gp : GP) (c Q : Nat) (o : Output) (base : Nat) (E : List (Nat × Nat)) (z : IS)
    (mem : Mem) : Prop :=
  ∃ bytes, gloop data .head 0 = .pause gp c ∧ gp.Fits ∧ HoldsBytes z.unread.repr z.unread.used
    (data.extract c data.size) ∧ z.format = .Gzip ∧ z.keeps_header = false ∧ z.part = toPart gp ∧
    z.output = outWith o bytes 0 ∧ z.checksum = chkOf .Gzip .empty ∧ z.total = 0 ∧ z.block = .None ∧
    z.state.codes = codesAt Q ∧ z.state.«$moved» = false ∧ Arrs z.state ∧
    z.state.hold = 0 ∧ z.state.bits = 0 ∧ z.state.fixed = false ∧
    OutG base 0 .empty [(Q, 5800)] E (fun _ => True) bytes .empty mem

/-- How `decode_piece` leaves a gzip member `PausedG` on `data` at byte `c`,
given `piece`, by where the scan of the two stops: paused again where it
pauses; failed where it fails; and past the header, on into the body as
`PieceOut` says, from byte `c`. The output's frontier moves past `base'`. -/
def PieceOutG (data piece : ByteArray) (c Q : Nat) (o : Output) (base' mx W : Nat) (E : List (Nat × Nat)) :
    RI × IS → Mem → Prop
  | (r, z'), mem =>
    (∀ g q, gloop (data ++ piece) .head 0 = .pause g q →
      r = .Ok (Int32.ofNat piece.size) ∧ PausedG (data ++ piece) g q Q o base' E z' mem) ∧
    (gloop (data ++ piece) .head 0 = .fail → (∃ e, r = .Err e ∧ e ≠ .TruncatedDeflateData) ∧
      z'.failed = true ∧ ∃ bytes, z'.output = outWith o bytes 0 ∧
        OutG base' 0 .empty [(Q, 5800)] E (fun _ => True) bytes .empty mem) ∧
    (∀ p, gloop (data ++ piece) .head 0 = .body p →
      PieceOut .Gzip data piece c Q o base' 0 mx W .empty E
        (fun more => Zlib.Resume.rest ⟨data ++ more, W⟩ ⟨p * 8, .empty⟩) .empty 0 .empty (r, z') mem)

/-- `decode_piece` on a gzip member `PausedG` reads on through its header from
what it kept and `piece`, the slice's bytes from `at`, as `PieceOutG` says. -/
theorem decode_piece_gzip {data piece : ByteArray} {gp : GP} {c Q : Nat} {o : Output} {base mx Lc W F : Nat}
    {E : List (Nat × Nat)} {z : IS} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!) (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30)
    (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size) (hn0 : 0 < piece.size)
    (hn : (data ++ piece).size < 2 ^ 30) (oq : Outq o .empty 0 mx W)
    (hroom : base + 8 * 273 + 1024 + wide ((data ++ piece).size - c) < 2 ^ 32)
    (hmem : base + wide ((data ++ piece).size - c) + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ piece).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F)
    (hc : ∀ p, gloop (data ++ piece) .head 0 = .body p →
      CapOk (Zlib.Resume.rest ⟨data ++ piece, W⟩ ⟨p * 8, .empty⟩) 0 Lc) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (PausedG data gp c Q o base E z)
      (PieceOutG data piece c Q o (base + wide ((data ++ piece).size - c)) mx W E) := by
  intro mem ⟨bytes, hg, hfit, hU, hfz, hk, hpart, hout, hck, htot, hblk, hcodes, hmv, hA, hho, hbits, hfx, hO⟩
  have hcd : c ≤ data.size := ((gloop_append data .empty .head 0 (Nat.zero_le _)).1 gp c hg).1
  have hsc : gloop (data ++ piece) .head 0 = gloop (data ++ piece) gp c :=
    ((gloop_append data piece .head 0 (Nat.zero_le _)).1 gp c hg).2
  have hsz : (data ++ piece).size = data.size + piece.size := ByteArray.size_append
  have hcD : c ≤ (data ++ piece).size := by omega
  have husz : (data.extract c data.size).size = data.size - c := by simp
  have hnn : (data.extract c data.size).size + piece.size = (data ++ piece).size - c := by omega
  obtain ⟨p, mem1, mem2, mem3, e1, e2, e3, hO3, hH3, hap, hp32, hc3, hsz3, hQ3⟩ :=
    piece_fill F (by simp) hO (fun _ _ _ _ _ => trivial) z.unread (data.extract c data.size) piece hU r a0 b0 «at» hd
      hab hb0 hs hr hn0 (by omega) (Nat.lt_trans (by decide) hFo)
      (by simp only [ByteArray.size_empty, Nat.zero_add, hnn]; exact hroom)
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
  have hB' : Base { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } (data ++ piece) c Q :=
    ⟨hcodes, hmv, rfl, ⟨hA.hl, hA.hw⟩⟩
  have hH3' : Kept (data ++ piece) c p Q { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) }
      mem3 := ⟨hH3, fun hf => absurd (show z.state.fixed = true from hf) (by rw [hfx]; decide)⟩
  have hdrop : ∀ {mem4 : Mem} {bytes' : TranslatedInflateReserve.Arr} {Fr : Mem → Prop},
      OutG (base + wide ((data ++ piece).size - c)) 0 .empty (blks p ((data ++ piece).size - c) Q) E Fr bytes' .empty
        mem4 →
      ∃ mem5, «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
          { ptr := Int32.ofNat p, bytes := Int32.ofNat ((data ++ piece).size - c) } mem4 F = .ok ((), mem5) ∧
        OutG (base + wide ((data ++ piece).size - c)) 0 .empty [(Q, 5800)] E (fun _ => True) bytes' .empty mem5 :=
    fun h => by
      obtain ⟨mem5, e, h5, -⟩ := OutG.drop F (by simp) (OutG.imp h fun _ => trivial) (fun _ _ _ _ _ => trivial) hpQ
      exact ⟨mem5, e, h5⟩
  refine Reaches.bind (decode_parts_gzip (Loop.piece hp32 hpQ oq hmem hFd hFo) hcD hfit (fun q hq => hc q
    (hsc.trans hq)) { z with state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } }
    hfz hk hpart rfl hB' hho hbits hfx hblk (by omega) hout hck htot hFo) ?_ mem3 (OutG.imp hO3 fun _ => hH3')
  intro a
  show Reaches F (pieceTail p ((data ++ piece).size - c) (data.size - c) piece.size a) _ _
  have hDs : ((data ++ piece).extract c (data ++ piece).size).size = (data ++ piece).size - c := by simp
  rcases hx : gloop (data ++ piece) gp c with ⟨g, q⟩ | q | _
  · rintro mem4 ⟨-, hpause, -⟩
    obtain ⟨rfl, hO4⟩ := hpause g q hx
    have hqD : q ≤ (data ++ piece).size := by
      have := ((gloop_append (data ++ piece) .empty gp c hcD).1 g q hx).1
      simpa using this
    have hcq : c ≤ q := by
      rw [gloop_piece _ hcD] at hx
      rcases hy : gloop ((data ++ piece).extract c (data ++ piece).size) gp 0 with ⟨g', q'⟩ | _ | _ <;>
        rw [hy] at hx <;> simp only [GR.shift, GR.pause.injEq, reduceCtorEq] at hx
      omega
    have hP4 : Piece (data ++ piece) c p mem4 := (OutG.fr hO4).1
    obtain ⟨mem5, e5, hO5⟩ := hdrop hO4
    have hRet := to_list_of_returns (input := linAt p ((data ++ piece).size - c)) (Pi := p)
      (data := (data ++ piece).extract c (data ++ piece).size) (F := F) rfl (by rw [hDs]) (Nat.le_refl _)
      (by omega) (a := q - c) (b := (data ++ piece).size - c) (by omega) (by omega) (by omega) (by omega)
    simp only [pieceTail, hz]
    rw [bind_ok _ _ _ _ _ _ (hRet mem4 hP4), bind_ok _ _ _ _ _ _ e5]
    have hex : ((data ++ piece).extract c (data ++ piece).size).extract (q - c) ((data ++ piece).size - c) =
        (data ++ piece).extract q (data ++ piece).size := by
      rw [ByteArray.extract_extract]
      congr 1 <;> omega
    have hHB : HoldsBytes (((data ++ piece).extract c (data ++ piece).size).extract (q - c)
        ((data ++ piece).size - c)).data (Int32.ofNat ((data ++ piece).size - c - (q - c)))
        ((data ++ piece).extract q (data ++ piece).size) := by
      rw [hex, show (data ++ piece).size - c - (q - c) =
        ((data ++ piece).extract q (data ++ piece).size).size by simp; omega]
      exact holds_self _
    refine ⟨_, _, rfl, fun g' q' hp => ?_, fun hp => ?_, fun p' hp => ?_⟩ <;> rw [hsc, hx] at hp
    · simp only [GR.pause.injEq] at hp
      obtain ⟨rfl, rfl⟩ := hp
      exact ⟨rfl, bytes, by rw [hsc, hx], gloop_fits _ gp c hfit hcD hx, hHB, hfz, hk, rfl, hout, hck, htot, hblk,
        hcodes, hmv, ⟨hA.hl, hA.hw⟩, hho, hbits, hfx, hO5⟩
    · cases hp
    · cases hp
  · have hrun : (fun more => Zlib.Resume.rest ⟨data ++ piece ++ more, W⟩ ⟨q * 8, .empty⟩) =
        fun more => Zlib.Resume.rest ⟨data ++ (piece ++ more), W⟩ ⟨q * 8, .empty⟩ :=
      funext fun _ => by rw [ByteArray.append_assoc]
    refine (piece_tail (c := c) (o := o) (base := base + wide ((data ++ piece).size - c)) (s := 0) (mx := mx)
      (w := W) (pre := .empty) (E := E) (run0 := fun m => Zlib.Resume.rest ⟨data ++ m, W⟩ ⟨q * 8, .empty⟩)
      (X := .empty) (t := 0) (out := .empty)
      (hz { z with state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } } (q - c)
        .Body z.header)
      hfz rfl hcd (by omega) (Nat.le_refl 0) hpQ hFo (fun x s' hx' y => ?_) a).mono
      (fun mem h => hrun ▸ h.1 q hx) (fun r mem h => ?_)
    · have := Zlib.Resume.rest_ext (data ++ x) y W ⟨q * 8, .empty⟩ () s' hx'
      rwa [ByteArray.append_assoc] at this
    · obtain ⟨r, z'⟩ := r
      refine ⟨fun g q' hp => ?_, fun hp => ?_, fun p' hp => ?_⟩ <;> rw [hsc, hx] at hp
      · cases hp
      · cases hp
      · cases hp
        exact h
  · rintro mem4 ⟨-, -, hfail⟩
    obtain ⟨e, q, hne, rfl, hO4⟩ := hfail hx
    obtain ⟨mem5, e5, hO5⟩ := hdrop hO4
    have hn1 : ∀ g q, gloop (data ++ piece) .head 0 ≠ .pause g q := fun g q hp => by rw [hsc, hx] at hp; cases hp
    have hn2 : ∀ p, gloop (data ++ piece) .head 0 ≠ .body p := fun p hp => by rw [hsc, hx] at hp; cases hp
    cases e <;> first
      | exact absurd rfl hne
      | (simp only [pieceTail]; rw [bind_ok _ _ _ _ _ _ e5]
         exact ⟨_, _, rfl, fun g q hp => absurd hp (hn1 g q), fun _ => ⟨⟨_, rfl, hne⟩, rfl, bytes, hout, hO5⟩,
           fun p hp => absurd hp (hn2 p)⟩)

end TranslatedInflateGzipPiece
