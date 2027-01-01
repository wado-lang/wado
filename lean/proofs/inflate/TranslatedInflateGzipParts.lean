import TranslatedInflateGzipScan

/-!
# `decode_parts` on a gzip header, as the scan reads it

A stream that keeps no header reads a gzip member's header pass by pass as
`gpass` says (`pass_scan`), and so, over all its passes, as `gloop` says
(`stage_scan`): it pauses where the scan pauses, in the part the scan pauses
in, fails where the scan fails, and reaches the blocks where the scan does.
From there `decode_parts` decodes the member on as it does past a whole
header (`decode_parts_gzip`).
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes TranslatedInflateBlocks
  TranslatedInflateReserve TranslatedInflateGrow TranslatedInflateFast TranslatedInflateStream TranslatedInflateResume
  TranslatedInflateGzip TranslatedInflateGzipScan

namespace TranslatedInflateGzipParts

/-- The stream's part for a scan's part. -/
def toPart : GP → Part
  | .head => .Header
  | .fields fl => .Fields fl
  | .counted f len fl => .Counted (f, Int32.ofNat len, fl)
  | .term f fl => .Terminated (f, fl)

/-- A field of known length the stream can count down. -/
def _root_.TranslatedInflateGzipScan.GP.Fits : GP → Prop
  | .counted _ len _ => len < 2 ^ 16
  | _ => True

/-- What one pass leaves, by what `gpass` says, for a stream `z0` with header
`w`. -/
def PassRes (z0 : IS) (w : «core:deflate/GzipHeader») (r : RU) (data : ByteArray) (gp : GP) (p : Nat)
    (res : Step (IS × RU)) : Prop :=
  match gpass data gp p with
  | .inr (gp', p') => res = .next (hz z0 p' (toPart gp') w, r)
  | .inl (.body q) => res = .next (hz z0 q .Body w, r)
  | .inl (.pause gp' q) => res = .done 1 (hz z0 q (toPart gp') w, .Err .TruncatedDeflateData)
  | .inl .fail => ∃ e q, e ≠ .TruncatedDeflateData ∧ res = .done 1 (hz z0 q .Header w, .Err e)

section
variable {input : Input} {data : ByteArray} {Pi F : Nat}

theorem pass_head (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) {z0 : IS}
    (hf : z0.format = .Gzip) (hk : z0.keeps_header = false) (he : z0.state.«end» = Int32.ofNat data.size)
    {p : Nat} (hp : p ≤ data.size) (hds : data.size < 2 ^ 31) (w : «core:deflate/GzipHeader») (r : RU) :
    Reads F (parts input (hz z0 p .Header w, r)) (Holds Pi data 0 data.size) (PassRes z0 w r data .head p) := by
  rw [parts_header input _ r rfl]
  have hfz : ((hz z0 p .Header w).format == .Zlib) = false := by simp only [hz, hf]; rfl
  by_cases hs : data.size < p + 4
  · simp only [«core:deflate/core:deflate/InflateStream::read_header», hfz, Bool.false_eq_true, ↓reduceIte,
      take_u32_short (input := input) (hz z0 p .Header w) (t := p) rfl he hp hs hds, pure_bind, nextPart]
    exact Reads.of_returns (Returns.pure _ _ _) (by simp only [PassRes, gpass, hs, ↓reduceIte]; rfl)
  · obtain ⟨y, hy, hok, hbad⟩ := read_header_gzip (F := F) hpi hil (hz z0 p .Header w) (t := p) hf rfl he
      (by omega) hds
    refine Reads.bind (Reads.of_returns (P := (· = y)) hy rfl) ?_
    rintro _ rfl
    by_cases hmo : MemberOk data p
    · rw [hok hmo]
      refine Reads.of_returns (Returns.pure _ _ _) ?_
      simp only [PassRes, gpass, hs, hmo, ↓reduceIte, withFlags, hz, hk, Bool.false_eq_true, skip]
      rw [show (4 : Int32) = Int32.ofNat 4 from rfl, i32_add]
      rfl
    · obtain ⟨e, rfl, hne⟩ := hbad hmo
      refine Reads.of_returns (Returns.pure _ _ _) ?_
      simp only [PassRes, gpass, hs, hmo, ↓reduceIte]
      refine ⟨e, p + 4, hne, ?_⟩
      simp only [hz, skip]
      rw [show (4 : Int32) = Int32.ofNat 4 from rfl, i32_add]

theorem pass_fields (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) {z0 : IS}
    (he : z0.state.«end» = Int32.ofNat data.size) {p : Nat} (hp : p ≤ data.size) (hds : data.size < 2 ^ 31)
    (fl : UInt8) (w : «core:deflate/GzipHeader») (r : RU) :
    Reads F (parts input (hz z0 p (.Fields fl) w, r)) (Holds Pi data 0 data.size)
      (PassRes z0 w r data (.fields fl) p) := by
  rw [parts_fields input _ r fl rfl]
  have done : ∀ (y : RP × IS) s, nextPart r y = pure s → PassRes z0 w r data (.fields fl) p s →
      Reads F (pure y >>= nextPart r) (Holds Pi data 0 data.size) (PassRes z0 w r data (.fields fl) p) :=
    fun y s e h => by rw [pure_bind, e]; exact Reads.of_returns (Returns.pure _ _ _) h
  by_cases h4 : fl.toNat &&& 4 ≠ 0
  · by_cases hs : data.size < p + 2
    · rw [open_extra_short (input := input) (hz z0 p (.Fields fl) w) rfl he hp hs hds h4]
      refine done _ _ rfl ?_
      simp only [PassRes, gpass, h4, hs, ne_eq, not_false_eq_true, ↓reduceIte]
      rfl
    · refine Reads.bind (Reads.of_returns (P := (· = _))
        (open_extra hpi hil (hz z0 p (.Fields fl) w) (p := p) rfl he (by omega) hds h4) rfl) ?_
      rintro _ rfl
      refine Reads.of_returns (Returns.pure _ _ _) ?_
      simp only [PassRes, gpass, h4, hs, ne_eq, not_false_eq_true, ↓reduceIte, toPart]
      simp only [hz, skip]
      rw [show (2 : Int32) = Int32.ofNat 2 from rfl, i32_add]
  · have h4' : fl.toNat &&& 4 = 0 := by omega
    by_cases h8 : fl.toNat &&& 8 ≠ 0
    · rw [open_name _ h4' h8]
      refine done _ _ rfl ?_
      simp only [PassRes, gpass, h4, h8, ne_eq, not_false_eq_true, ↓reduceIte]
      rfl
    · have h8' : fl.toNat &&& 8 = 0 := by omega
      by_cases h16 : fl.toNat &&& 16 ≠ 0
      · rw [open_comment _ h4' h8' h16]
        refine done _ _ rfl ?_
        simp only [PassRes, gpass, h4, h8, h16, ne_eq, not_false_eq_true, ↓reduceIte]
        rfl
      · have h16' : fl.toNat &&& 16 = 0 := by omega
        by_cases h2 : fl.toNat &&& 2 ≠ 0
        · rw [open_crc _ h4' h8' h16' h2]
          refine done _ _ rfl ?_
          simp only [PassRes, gpass, h4, h8, h16, h2, ne_eq, not_false_eq_true, ↓reduceIte]
          rfl
        · rw [open_body _ h4' h8' h16' (by omega)]
          refine done _ _ rfl ?_
          simp only [PassRes, gpass, h4, h8, h16, h2, ↓reduceIte]
          rfl

theorem pass_counted {z0 : IS} (hk : z0.keeps_header = false) (he : z0.state.«end» = Int32.ofNat data.size)
    {p : Nat} (hp : p ≤ data.size) (hds : data.size < 2 ^ 31) (f : UInt8) {len : Nat} (hl : len < 2 ^ 16)
    (fl : UInt8) (w : «core:deflate/GzipHeader») (r : RU) :
    Reads F (parts input (hz z0 p (toPart (.counted f len fl)) w, r)) (Holds Pi data 0 data.size)
      (PassRes z0 w r data (.counted f len fl) p) := by
  simp only [toPart]
  rw [parts_counted z0 he hp (by omega) hds f fl w r]
  by_cases hs : p + len ≤ data.size
  · simp only [hs, ↓reduceIte,
      keep_off (input := input) (hz z0 (p + len) (.Counted (f, Int32.ofNat len, fl)) w) hk, pure_bind]
    exact Reads.of_returns (Returns.pure _ _ _) (by simp only [PassRes, gpass, hs, ↓reduceIte]; rfl)
  · simp only [hs, ↓reduceIte]
    refine Reads.of_returns (Returns.pure _ _ _) ?_
    simp only [PassRes, gpass, hs, ↓reduceIte, toPart, i32_sub len (data.size - p) (by omega),
      show len - (data.size - p) = p + len - data.size by omega]

theorem pass_term (hpi : input.block.ptr = Int32.ofNat Pi) {z0 : IS} (hk : z0.keeps_header = false)
    (he : z0.state.«end» = Int32.ofNat data.size) {p : Nat} (hp : p ≤ data.size) (hds : data.size < 2 ^ 31)
    (hF : data.size < F) (f fl : UInt8) (w : «core:deflate/GzipHeader») (r : RU) :
    Reads F (parts input (hz z0 p (.Terminated (f, fl)) w, r)) (Holds Pi data 0 data.size)
      (PassRes z0 w r data (.term f fl) p) := by
  obtain ⟨a, b, c, d⟩ := zeroFrom_spec data _ p rfl hp
  have hkf := keep_off (input := input) (hz z0 (zeroFrom data p + 1) (.Terminated (f, fl)) w) hk f
    (Int32.ofNat p) (Int32.ofNat (zeroFrom data p - p))
  have h := parts_terminated (input := input) hpi z0 he a b c d hds hF f fl w r
    (KP := (· = ((), hz z0 (zeroFrom data p + 1) (.Terminated (f, fl)) w))) fun _ =>
      Reads.of_returns (hkf ▸ Returns.pure _ _ _) rfl
  intro m0 hm
  refine (h m0 hm).mono (fun _ h => h) ?_
  rintro res mem ⟨rfl, hr⟩
  refine ⟨rfl, ?_⟩
  rcases hr with ⟨hz', rfl⟩ | ⟨hlt, x, rfl, rfl⟩
  · simp only [PassRes, gpass, hz', Nat.lt_irrefl, ↓reduceIte]
    rfl
  · simp only [PassRes, gpass, hlt, ↓reduceIte]
    rfl

/-- One pass of the stream from a scan's part, as `gpass` says. -/
theorem pass_scan (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) {z0 : IS}
    (hf : z0.format = .Gzip) (hk : z0.keeps_header = false) (he : z0.state.«end» = Int32.ofNat data.size)
    {p : Nat} (hp : p ≤ data.size) (hds : data.size < 2 ^ 31) (hF : data.size < F) {gp : GP} (hfit : gp.Fits)
    (w : «core:deflate/GzipHeader») (r : RU) :
    Reads F (parts input (hz z0 p (toPart gp) w, r)) (Holds Pi data 0 data.size) (PassRes z0 w r data gp p) := by
  cases gp with
  | head => exact pass_head hpi hil hf hk he hp hds w r
  | fields fl => exact pass_fields hpi hil he hp hds fl w r
  | counted f len fl => exact pass_counted hk he hp hds f hfit fl w r
  | term f fl => exact pass_term hpi hk he hp hds hF f fl w r

end

theorem rank_pos (gp : GP) : 1 ≤ rank gp := by
  cases gp <;> simp only [rank, frank] <;> omega

theorem rank_le (gp : GP) : rank gp ≤ 11 := by
  cases gp <;> simp only [rank] <;> (try have := frank_le ‹_›) <;> omega

/-- A pass leaves a field the stream can count down. -/
theorem gpass_fits {D : ByteArray} {gp : GP} {p : Nat} (h : gp.Fits) (hp : p ≤ D.size) :
    (∀ g q, gpass D gp p = .inr (g, q) → g.Fits) ∧ (∀ g q, gpass D gp p = .inl (.pause g q) → g.Fits) := by
  have hlev : lev D p 2 < 2 ^ 16 := by
    rw [lev_two]; have := D[p]!.toNat_lt; have := D[p + 1]!.toNat_lt; omega
  refine ⟨fun g q e => ?_, fun g q e => ?_⟩ <;> cases gp <;> simp only [gpass] at e <;>
    repeat' (first | (cases e; done) | split at e)
  all_goals (cases e; simp only [GP.Fits] at h ⊢ <;> omega)

section
variable {input : Input} {data : ByteArray} {Pi F : Nat}

/-- The stream's passes from a scan's part, until the scan stops: into the
blocks where it reaches them, paused in the part it pauses in, or failed where
it fails. -/
theorem stage_scan (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) {z0 : IS}
    (hf : z0.format = .Gzip) (hk : z0.keeps_header = false) (he : z0.state.«end» = Int32.ofNat data.size)
    {m0 : Mem} (hm : Holds Pi data 0 data.size m0) (hds : data.size < 2 ^ 31) (hF : data.size < F)
    (w : «core:deflate/GzipHeader») {Q : Nat × (IS × RU) → Mem → Prop} :
    ∀ G gp p, gp.Fits → p ≤ data.size → rank gp < G →
      (∀ q G', gloop data gp p = .body q → G ≤ G' + rank gp →
        Reaches F (loopN (parts input) G' (hz z0 q .Body w, default)) (· = m0) Q) →
      (∀ g q, gloop data gp p = .pause g q → Q (1, (hz z0 q (toPart g) w, .Err .TruncatedDeflateData)) m0) →
      (gloop data gp p = .fail → ∀ e q, e ≠ .TruncatedDeflateData → Q (1, (hz z0 q .Header w, .Err e)) m0) →
      Reaches F (loopN (parts input) G (hz z0 p (toPart gp) w, default)) (· = m0) Q := by
  intro G
  induction G with
  | zero => intro _ _ _ _ hr; omega
  | succ G ih =>
    intro gp p hfit hp hr hb hpz hfl
    refine pass_reads (by omega) hm (pass_scan hpi hil hf hk he hp hds hF hfit w default) fun res hres => ?_
    unfold PassRes at hres
    split at hres
    · rename_i gp' p' h
      subst hres
      dsimp only
      rw [Nat.add_sub_cancel]
      have := gpass_rank h
      exact ih gp' p' ((gpass_fits hfit hp).1 _ _ h) (gpass_le hp h) (by omega)
        (fun q G' hq hG => hb q G' (by rw [gloop_step h]; exact hq) (by omega))
        (fun g q hq => hpz g q (by rw [gloop_step h]; exact hq)) fun hq => hfl (by rw [gloop_step h]; exact hq)
    · rename_i q h
      subst hres
      dsimp only
      rw [Nat.add_sub_cancel]
      exact hb q G (gloop_stop h) (by have := rank_pos gp; omega)
    · rename_i g q h
      subst hres
      exact hpz g q (gloop_stop h)
    · rename_i h
      obtain ⟨e, q, hne, rfl⟩ := hres
      exact hfl (gloop_stop h) e q hne

end

theorem hz_self (z : IS) (hn : z.state.next = 0) : hz z 0 z.part z.header = z := by
  rcases z with ⟨_, _, ⟨_, _, _, _, _, _, _, _, _, _, _, _, _⟩, _, _, _, _, _, _, _, _, _, _, _⟩
  simp only at hn
  subst hn
  rfl

/-- What `decode_parts` leaves of a gzip member's header read from part `gp`
on the piece of the input `D` from byte `a`, by where the scan of `D` from `a`
stops: on into the body as `PartsFrom` says, from where the scan reaches the
blocks; paused in the part the scan pauses in; failed where it fails. Both of
the last leave the memory as it was. -/
def HeaderFrom (D : ByteArray) (a : Nat) (gp : GP) (Pi mi Q : Nat) (z : IS) (o : Output) (base mx W : Nat)
    (E : List (Nat × Nat)) (H : Mem → Prop) (r : RU × IS) (mem : Mem) : Prop :=
  (∀ p, gloop D gp a = .body p → PartsFrom .Gzip (D.extract a D.size)
      (BodyFrom D a Pi mi Q (hz z (p - a) .Body z.header) o base 0 mx W .empty E
        (Zlib.Resume.rest ⟨D, W⟩ ⟨p * 8, .empty⟩)
        (fun more => Zlib.Resume.rest ⟨D ++ more, W⟩ ⟨p * 8, .empty⟩) .empty .empty 0) r mem) ∧
    (∀ g q, gloop D gp a = .pause g q →
      r = (.Err .TruncatedDeflateData, hz z (q - a) (toPart g) z.header) ∧ H mem) ∧
    (gloop D gp a = .fail → ∃ e q, e ≠ .TruncatedDeflateData ∧ r = (.Err e, hz z q .Header z.header) ∧ H mem)

theorem seekIn_start (st : St) (D : ByteArray) (a q : Nat) (hh : st.hold = 0) (hb : st.bits = 0) :
    { st with next := Int32.ofNat q } = seekIn { st with next := Int32.ofNat q } D a ((q + a) * 8) 0 := by
  cases st
  simp only at hh hb
  subst hh hb
  simp only [seekIn, seek, lsb, Nat.add_zero, Nat.mul_div_cancel _ (show 0 < 8 by decide), Nat.add_sub_cancel]
  rfl

/-- The scan of all the input from `a` is the scan of the piece from `a`. -/
theorem gloop_piece (D : ByteArray) {a : Nat} (ha : a ≤ D.size) (gp : GP) :
    gloop D gp a = (gloop (D.extract a D.size) gp 0).shift a := by
  have h := gloop_shift (D.extract 0 a) (D.extract a D.size) gp 0 (Nat.zero_le _)
  rwa [Zlib.Shift.extract_split D ha, Nat.zero_add, ByteArray.size_extract, Nat.min_eq_left ha,
    Nat.sub_zero] at h

/-- `decode_parts` on a gzip member that keeps no header, in part `gp` of its
header at the start of the piece of the input `D` from byte `a`, as
`HeaderFrom` says. -/
theorem decode_parts_gzip {input : Input} {D : ByteArray} {a Pi mi Q : Nat} {o : Output} {base mx Lc W F : Nat}
    {E : List (Nat × Nat)} (L : Loop input D a Pi mi Q o base 0 mx Lc W F .empty) (ha : a ≤ D.size) {gp : GP}
    (hfit : gp.Fits)
    (hc : ∀ p, gloop D gp a = .body p → CapOk (Zlib.Resume.rest ⟨D, W⟩ ⟨p * 8, .empty⟩) 0 Lc) {bytes : Arr}
    (z : IS) (hfmt : z.format = .Gzip) (hk : z.keeps_header = false) (hpart : z.part = toPart gp)
    (hn : z.state.next = 0) (hB : Base z.state D a Q) (hho : z.state.hold = 0) (hbits : z.state.bits = 0)
    (hfx : z.state.fixed = false) (hblk : z.block = .None) (hds : D.size - a < 2 ^ 31)
    (hout : z.output = outWith o bytes 0) (hck : z.checksum = chkOf .Gzip .empty) (htot : z.total = 0)
    (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_parts» z input)
      (OutG base 0 .empty (blks Pi mi Q) E (Kept D a Pi Q z.state) bytes .empty)
      (HeaderFrom D a gp Pi mi Q z o base mx W E
        (OutG base 0 .empty (blks Pi mi Q) E (Kept D a Pi Q z.state) bytes .empty)) := by
  have hBs : (D.extract a D.size).size = D.size - a := by simp
  have hil : input.len = Int32.ofNat (D.extract a D.size).size := by rw [L.hil, hBs]
  have he : z.state.«end» = Int32.ofNat (D.extract a D.size).size := by rw [hB.he, hBs]
  have hsh := gloop_piece D ha gp
  refine TranslatedInflateStream.decode_parts_of fun mem hO => ?_
  have hm : Holds Pi (D.extract a D.size) 0 (D.extract a D.size).size mem := (OutG.fr hO).1
  have hr : rank gp < F := by have := rank_le gp; omega
  suffices h : Reaches F (loopN (parts input) F (hz z 0 (toPart gp) z.header, default)) (· = mem)
      (fun r m => r.1 = 1 ∧ HeaderFrom D a gp Pi mi Q z o base mx W E
        (OutG base 0 .empty (blks Pi mi Q) E (Kept D a Pi Q z.state) bytes .empty) (r.2.2, r.2.1) m) by
    rw [← hpart, hz_self z hn] at h
    exact h mem rfl
  refine stage_scan L.hpi hil hfmt hk he hm (by omega) (by have := L.hFd; omega) z.header F gp 0 hfit
    (Nat.zero_le _) hr (fun q G' hq hG => ?_) (fun g q hq => ⟨rfl, ?_, ?_, ?_⟩)
    (fun hq e q hne => ⟨rfl, ?_, ?_, ?_⟩)
  · have hqD : q ≤ D.size - a := hBs ▸ gloop_le _ gp 0 (Nat.zero_le _) hq
    have := rank_le gp
    refine (trailed_resumes_loop L (Zlib.Resume.rest ⟨D, W⟩ ⟨(q + a) * 8, .empty⟩) (hc (q + a)
      (by rw [hsh, hq]; rfl)) (hz z q .Body z.header) .empty 0 (show z.format ≠ .Raw by rw [hfmt]; nofun) rfl rfl
      (bytes := bytes) (by simp only [hz, hout, ByteArray.size_empty, Nat.add_zero])
      (seekIn_start z.state D a q hho hbits) (hB.of rfl rfl rfl rfl rfl) ⟨by omega, by omega, by omega, by decide⟩
      (by omega) (by decide) (by simp) rfl (by simp only [hz, hck, hfmt]) htot hFo G' (by omega)).mono
      (fun m e => by
        subst e
        exact ⟨OutG.imp hO fun h => ⟨h.1, fun hf => absurd (show z.state.fixed = true from hf)
          (by rw [hfx]; decide)⟩, by show Cont _ _ _ _ _ z.block _ _; rw [hblk]; rfl⟩) ?_
    rintro r mem' ⟨h1, hT⟩
    refine ⟨h1, fun p hp => ?_, fun g q' hp => ?_, fun hp => ?_⟩ <;> rw [hsh, hq] at hp <;>
      simp only [GR.shift] at hp
    · cases hp
      rw [Nat.add_sub_cancel]
      rcases hT with h | ⟨z', q', hD, hn', hq', hT⟩
      · exact .inl h
      · exact .inr ⟨z', hD, .inr ⟨nofun, q', hn', hq', hT⟩⟩
    · cases hp
    · cases hp
  · intro p hp
    rw [hsh, hq] at hp
    nomatch hp
  · intro g' q' hp
    rw [hsh, hq] at hp
    simp only [GR.shift, GR.pause.injEq] at hp
    obtain ⟨rfl, rfl⟩ := hp
    exact ⟨by rw [Nat.add_sub_cancel], hO⟩
  · intro hp
    rw [hsh, hq] at hp
    nomatch hp
  · intro p hp
    rw [hsh, hq] at hp
    nomatch hp
  · intro g' q' hp
    rw [hsh, hq] at hp
    nomatch hp
  · exact fun _ => ⟨e, q, hne, rfl, hO⟩

end TranslatedInflateGzipParts
