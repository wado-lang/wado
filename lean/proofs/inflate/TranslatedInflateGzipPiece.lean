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
in that part with the bytes from `c` kept unread, no output yet, the output
beside the staging array as `Paused` has it, and bytes staged unless it has
been fed none. -/
def PausedG (data : ByteArray) (gp : GP) (c Q : Nat) (o : Output) (base T : Nat) (E : List (Nat × Nat)) (z : IS)
    (mem : Mem) : Prop :=
  ∃ bytes, gloop data .head 0 = .pause gp c ∧ gp.Fits ∧ HoldsBytes z.unread.repr z.unread.used
    (data.extract c data.size) ∧ z.format = .Gzip ∧ z.keeps_header = false ∧ z.part = toPart gp ∧
    z.output = outWith o bytes 0 ∧ z.checksum = chkOf .Gzip .empty ∧ z.total = 0 ∧ z.block = .None ∧
    z.state.codes = codesAt Q ∧ z.state.«$moved» = false ∧ Arrs z.state ∧
    z.state.hold = 0 ∧ z.state.bits = 0 ∧ z.state.fixed = false ∧
    OutS base T Q z.staging 0 .empty E bytes .empty mem ∧ (Staged z ∨ data = .empty)

/-- How `decode_piece` leaves a gzip member `PausedG` on `data` at byte `c`,
given `piece`, by where the scan of the two stops: paused again where it
pauses; failed where it fails; and past the header, on into the body as
`PieceOut` says, from byte `c`. -/
def PieceOutG (data piece : ByteArray) (c Q : Nat) (o : Output) (base mx W T : Nat) (E : List (Nat × Nat)) :
    RI × IS → Mem → Prop
  | (r, z'), mem =>
    (∀ g q, gloop (data ++ piece) .head 0 = .pause g q →
      r = .Ok (Int32.ofNat piece.size) ∧ PausedG (data ++ piece) g q Q o base T E z' mem) ∧
    (gloop (data ++ piece) .head 0 = .fail → (∃ e, r = .Err e ∧ e ≠ .TruncatedDeflateData) ∧
      z'.failed = true ∧ ∃ bytes, z'.output = outWith o bytes 0 ∧
        OutS base T Q z'.staging 0 .empty E bytes .empty mem) ∧
    (∀ p, gloop (data ++ piece) .head 0 = .body p →
      PieceOut .Gzip data piece c Q o base 0 mx W T .empty E
        (fun more => Zlib.Resume.rest ⟨data ++ more, W⟩ ⟨p * 8, .empty⟩) .empty 0 .empty (r, z') mem)

/-- `decode_piece` on a gzip member `PausedG` reads on through its header from
what it kept and `piece`, the slice's bytes from `at`, as `PieceOutG` says. -/
theorem decode_piece_gzip {data piece : ByteArray} {gp : GP} {c Q : Nat} {o : Output} {base mx Lc W T T' F : Nat}
    {E : List (Nat × Nat)} {z : IS} (r : Array UInt8) (a0 b0 «at» : Nat)
    (hd : ∀ k, k < piece.size → r[a0 + «at» + k]! = piece[k]!) (hab : a0 ≤ b0) (hb0 : b0 < 2 ^ 30)
    (hs : «at» + piece.size ≤ b0 - a0) (hr : b0 ≤ r.size) (hn : (data ++ piece).size - c ≤ T') (hT : T ≤ T') (hT' : T' < 2 ^ 30) (oq : Outq o .empty 0 mx W)
    (hroom : 2 * (base + 4 * T' + 1024) + 8 * 273 + 1024 < 2 ^ 32)
    (hmem : base + 4 * T' + 1024 + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ piece).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F)
    (hc : ∀ p, gloop (data ++ piece) .head 0 = .body p →
      CapOk (Zlib.Resume.rest ⟨data ++ piece, W⟩ ⟨p * 8, .empty⟩) 0 Lc) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_piece» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat b0 } (Int32.ofNat «at») (Int32.ofNat piece.size))
      (PausedG data gp c Q o base T E z)
      (PieceOutG data piece c Q o base mx W T' E) := by
  intro mem ⟨bytes, hg, hfit, hU, hfz, hk, hpart, hout, hck, htot, hblk, hcodes, hmv, hA, hho, hbits, hfx,
    ⟨Sp, C, kc, hSt, hSQ, hO⟩, hfr⟩
  by_cases hnz : 0 < piece.size ∨ Staged z
  rotate_left
  · have hns : ¬ Staged z := fun h => hnz (.inr h)
    rcases hfr with h | rfl
    · exact absurd h hns
    obtain rfl := empty_of_size (show piece.size = 0 by
      have h0 : ¬ 0 < piece.size := fun h => hnz (.inl h)
      omega)
    have hg0 : gloop .empty .head 0 = .pause .head 0 := by rw [gloop_eq]; simp [gpass]
    rw [hg0] at hg
    cases hg
    obtain ⟨hstg, rfl⟩ := hSt.unstaged hns
    have hu : z.unread.used = Int32.ofNat 0 := by have := hU.hu; simpa using this
    have e := decode_piece_empty
      (zz := { z with staging := linAt 0 0, state := { z.state with next := 0, «end» := Int32.ofNat 0 } })
      r a0 b0 «at» hu hstg hab hb0 (by simpa using hs) hr (OutG.heap hO) (Nat.lt_trans (by decide) hFo)
      (decode_parts_header_short (input := stagedAt 0 0 0) (D := .empty)
        { z with staging := linAt 0 0, state := { z.state with next := 0, «end» := Int32.ofNat 0 } }
        (by simp only [hfz]; nofun) hpart rfl rfl (by decide) (Nat.le_of_lt (Nat.lt_trans (by decide) hFo))) rfl rfl rfl
    have hg00 : gloop (ByteArray.empty ++ ByteArray.empty) .head 0 = .pause .head 0 := by
      rw [ByteArray.empty_append]; exact hg0
    refine ⟨_, _, e, ?_, ?_, ?_⟩
    rotate_left
    · intro hx; rw [hg00] at hx; cases hx
    · intro p hx; rw [hg00] at hx; cases hx
    intro g q hx
    rw [hg00] at hx
    cases hx
    simp only [ByteArray.empty_append]
    refine ⟨rfl, bytes, hg0, hfit, holds_emptyList, hfz, hk, hpart, hout, hck, htot, hblk, hcodes, hmv,
      ⟨hA.hl, hA.hw⟩, hho, hbits, hfx, ?_, .inr rfl⟩
    rw [← hstg]
    exact OutS.mono ⟨Sp, 0, kc, hSt, hSQ, hO⟩ (Nat.le_refl _) hT hT'
  have hcd : c ≤ data.size := ((gloop_append data .empty .head 0 (Nat.zero_le _)).1 gp c hg).1
  have hsc : gloop (data ++ piece) .head 0 = gloop (data ++ piece) gp c :=
    ((gloop_append data piece .head 0 (Nat.zero_le _)).1 gp c hg).2
  have hsz : (data ++ piece).size = data.size + piece.size := ByteArray.size_append
  have hcD : c ≤ (data ++ piece).size := by omega
  have husz : (data.extract c data.size).size = data.size - c := by simp
  have hnn : (data.extract c data.size).size + piece.size = (data ++ piece).size - c := by omega
  obtain ⟨Sp', C', kc', mem1, mem2, mem3, e1, e2, e3, hS1, hnC, hCC, hO3, hH3, hap, hp32, hh1, -, -, -⟩ :=
    piece_fill F (by simp) hSt hSQ hO (fun _ _ _ _ _ => trivial) z.unread (data.extract c data.size) piece hU r a0 b0
      «at» hd hab hb0 hs hr (by rw [hnn]; exact hnz.imp (fun _ => by omega) hSt.ne) (by omega) hT hT' (Nat.lt_trans (by decide) hFo)
      (by simp only [ByteArray.size_empty, Nat.zero_add]; exact hroom)
  have hCne := hSt.ne
  obtain ⟨L, hstg, hLC, hC2, -, -, -⟩ := hSt
  rw [hnn] at e1 e2 e3 hS1 hnC
  rw [← extract_tail_append data piece c hcd] at hH3
  have hC' : 0 < C' := by rcases hnz with h | h <;> first | omega | (have := hCne h; omega)
  have hSQ' : Sp' ≠ Q := by omega
  have hmem' : base + 2 * C' + 32 * kc' + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32 := by
    have h := stage_mem hS1.kc hmem
    rwa [← Nat.add_assoc] at h
  have hB' : Base { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } (data ++ piece) c Q :=
    ⟨hcodes, hmv, rfl, ⟨hA.hl, hA.hw⟩⟩
  have hH3' : Kept (data ++ piece) c Sp' Q
      { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } mem3 :=
    ⟨hH3, fun hf => absurd (show z.state.fixed = true from hf) (by rw [hfx]; decide)⟩
  have hO5 : ∀ {mem4 : Mem} {bytes' : Arr} {Fr : Mem → Prop},
      OutG (base + 2 * C' + 32 * kc') 0 .empty (blks Sp' C' Q) E Fr bytes' .empty mem4 →
      OutS base T' Q (stagedAt Sp' C' ((data ++ piece).size - c)) 0 .empty E bytes' .empty mem4 :=
    OutS.of_staged hS1 hC' hSQ'
  have hparts := decode_parts_gzip (E := E) (Loop.piece hnC hp32 hSQ' oq hmem' hFd hFo) hcD hfit
    (fun q hq => hc q (hsc.trans hq))
    { z with
      staging := linAt 0 0, state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } }
    hfz hk hpart rfl hB' hho hbits hfx hblk (by omega) hout hck htot hFo
  have hDs : ((data ++ piece).extract c (data ++ piece).size).size = (data ++ piece).size - c := by simp
  refine decode_piece_runs (u := data.extract c data.size) (n := (data ++ piece).size - c) r a0 b0 «at» hU.hu hnn
    (by rw [hstg]) (by omega) e1 hh1 e2 e3 (fun mem h => by rw [h]; exact hparts mem3 (OutG.imp hO3 fun _ => hH3'))
    (fun a mem h => ?_) fun a => ?_
  · rcases hx : gloop (data ++ piece) gp c with ⟨g, q⟩ | q | _
    · obtain ⟨rfl, hH⟩ := h.2.1 g q hx
      exact ⟨rfl, OutG.heap hH⟩
    · exact PartsFrom.staging (fun _ _ h => BodyFrom.staging h) (h.1 q hx)
    · obtain ⟨e, q, -, rfl, hH⟩ := h.2.2 hx
      exact ⟨rfl, OutG.heap hH⟩
  rw [husz]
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
    have hP4 : Piece (data ++ piece) c Sp' mem4 := (OutG.fr hO4).1
    have hRet := to_list_of_returns (input := stagedAt Sp' C' ((data ++ piece).size - c)) (Pi := Sp')
      (data := (data ++ piece).extract c (data ++ piece).size) (F := F) (L := (data ++ piece).size - c) rfl rfl
      (by omega) (by omega) (a := q - c) (b := (data ++ piece).size - c) (by omega) (by omega) (by omega) (by omega)
    simp only [pieceTail, hz]
    rw [bind_ok _ _ _ _ _ _ (hRet mem4 hP4)]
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
        hcodes, hmv, ⟨hA.hl, hA.hw⟩, hho, hbits, hfx, hO5 hO4, .inl (hS1.staged hC')⟩
    · cases hp
    · cases hp
  · have hrun : (fun more => Zlib.Resume.rest ⟨data ++ piece ++ more, W⟩ ⟨q * 8, .empty⟩) =
        fun more => Zlib.Resume.rest ⟨data ++ (piece ++ more), W⟩ ⟨q * 8, .empty⟩ :=
      funext fun _ => by rw [ByteArray.append_assoc]
    refine (piece_tail (c := c) (o := o) (base := base) (s := 0) (mx := mx)
      (w := W) (pre := .empty) (E := E) (run0 := fun m => Zlib.Resume.rest ⟨data ++ m, W⟩ ⟨q * 8, .empty⟩)
      (X := .empty) (t := 0) (out := .empty)
      (hz { z with
        staging := linAt 0 0, state := { z.state with next := 0, «end» := Int32.ofNat ((data ++ piece).size - c) } }
        (q - c) .Body z.header)
      hfz rfl hcd (by omega) hS1 hC' hSQ' hFo (fun x s' hx' y => ?_) a).mono
      (fun mem h => hrun ▸ h.1 q hx) (fun r mem h => ?_)
    · have := Zlib.Resume.rest_ext.ok (more := y) hx'
      rwa [ByteArray.append_assoc] at this
    · obtain ⟨r, z'⟩ := r
      refine ⟨fun g q' hp => ?_, fun hp => ?_, fun p' hp => ?_⟩ <;> rw [hsc, hx] at hp
      · cases hp
      · cases hp
      · cases hp
        exact h
  · rintro mem4 ⟨-, -, hfail⟩
    obtain ⟨e, q, hne, rfl, hO4⟩ := hfail hx
    have hn1 : ∀ g q, gloop (data ++ piece) .head 0 ≠ .pause g q := fun g q hp => by rw [hsc, hx] at hp; cases hp
    have hn2 : ∀ p, gloop (data ++ piece) .head 0 ≠ .body p := fun p hp => by rw [hsc, hx] at hp; cases hp
    cases e <;> first
      | exact absurd rfl hne
      | exact ⟨_, _, rfl, fun g q hp => absurd hp (hn1 g q), fun _ => ⟨⟨_, rfl, hne⟩, rfl, bytes, hout, hO5 hO4⟩,
          fun p hp => absurd hp (hn2 p)⟩

end TranslatedInflateGzipPiece
