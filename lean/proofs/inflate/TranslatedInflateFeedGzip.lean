import TranslatedInflateGzipLoop
import TranslatedInflateFeedZlib

/-!
# A gzip member fed its input in pieces

`grun w` is the spec's run of a gzip member under a window of `w`, as a
function of all its input so far. `FedG` holds of a member before the end of
its header as `PausedG` says, and past it as `Fed` says under `grun w`. A call
of `update` keeps it as `FedOut` says, so `feedAll` follows the member through
all its pieces, and where the calls end it, all they returned is what `gzipAt`
writes.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateOutput TranslatedInflatePiece TranslatedInflateFast
  TranslatedInflateStream TranslatedInflateResume TranslatedInflateUpdate TranslatedInflateOpen TranslatedInflateFeed
  TranslatedInflateFeedZlib TranslatedInflateGzipScan TranslatedInflateGzipParts TranslatedInflateGzipPiece
  TranslatedInflateGzipLoop

namespace TranslatedInflateFeedGzip

open Zlib.Shift (Result.unshift extract_split)
open Zlib.Window (Result.prepend)

/-! ## Where the blocks start -/

/-- A pass goes no further back than where it starts. -/
theorem gpass_ge {D : ByteArray} {gp gp' : GP} {p p' : Nat} (hp : p ≤ D.size) (h : gpass D gp p = .inr (gp', p')) :
    p ≤ p' := by
  have hz := (zeroFrom_spec D _ p rfl hp).1
  cases gp <;> simp only [gpass] at h <;> repeat' (first | (cases h; done) | split at h)
  all_goals (cases h; omega)

/-- A scan reaches the blocks no further back than where it starts. -/
theorem gloop_ge (D : ByteArray) (gp : GP) (p : Nat) (hp : p ≤ D.size) {e : Nat} (h : gloop D gp p = .body e) :
    p ≤ e := by
  rw [gloop_eq] at h
  match hg : gpass D gp p with
  | .inl r =>
    rw [hg] at h
    dsimp only at h
    subst h
    exact Nat.le_of_eq (gpass_body hg).symm
  | .inr (g, q) =>
    rw [hg] at h
    exact Nat.le_trans (gpass_ge hp hg) (gloop_ge D g q (gpass_le hp hg) h)
termination_by rank gp
decreasing_by exact gpass_rank hg

/-- A pass that pauses on `D`, given more input, stops again short of the
blocks, or goes on from past the end of `D`. -/
theorem gpass_past (D M : ByteArray) {gp g : GP} {p q : Nat} (hp : p ≤ D.size)
    (h : gpass D gp p = .inl (.pause g q)) :
    (∀ e, gpass (D ++ M) gp p ≠ .inl (.body e)) ∧ ∀ g' q', gpass (D ++ M) gp p = .inr (g', q') → D.size < q' := by
  have hs : D.size ≤ (D ++ M).size := by rw [ByteArray.size_append]; omega
  cases gp with
  | head =>
    simp only [gpass] at h
    by_cases h1 : D.size < p + 4 <;> simp only [h1, ↓reduceIte] at h
    · refine ⟨fun e hq => ?_, fun g' q' hq => ?_⟩ <;> simp only [gpass] at hq
      · repeat' (first | (cases hq; done) | split at hq)
      · repeat' (first | (cases hq; done) | split at hq)
        cases hq; omega
    · repeat' (first | (cases h; done) | split at h)
  | fields fl =>
    simp only [gpass] at h
    by_cases h4 : fl.toNat &&& 4 ≠ 0
    · by_cases h1 : D.size < p + 2 <;> simp only [h4, h1, ne_eq, not_false_eq_true, ↓reduceIte] at h
      · refine ⟨fun e hq => ?_, fun g' q' hq => ?_⟩ <;>
          simp only [gpass, h4, ne_eq, not_false_eq_true, ↓reduceIte] at hq
        · repeat' (first | (cases hq; done) | split at hq)
        · repeat' (first | (cases hq; done) | split at hq)
          cases hq; omega
      · cases h
    · simp only [h4, ↓reduceIte] at h
      repeat' (first | (cases h; done) | split at h)
  | counted f len fl =>
    simp only [gpass] at h
    by_cases h1 : p + len ≤ D.size <;> simp only [h1, ↓reduceIte] at h
    · cases h
    · refine ⟨fun e hq => ?_, fun g' q' hq => ?_⟩ <;> simp only [gpass] at hq
      · repeat' (first | (cases hq; done) | split at hq)
      · repeat' (first | (cases hq; done) | split at hq)
        cases hq; omega
  | term f fl =>
    simp only [gpass] at h
    by_cases h1 : zeroFrom D p < D.size <;> simp only [h1, ↓reduceIte] at h
    · cases h
    · obtain ⟨-, hle, -, -⟩ := zeroFrom_spec D _ p rfl hp
      have he := zeroFrom_append_end D M hp (by omega)
      have hge := (zeroFrom_spec (D ++ M) _ D.size rfl hs).1
      refine ⟨fun e hq => ?_, fun g' q' hq => ?_⟩ <;> simp only [gpass] at hq
      · repeat' (first | (cases hq; done) | split at hq)
      · repeat' (first | (cases hq; done) | split at hq)
        cases hq; omega

/-- A scan that pauses on `D` reaches the blocks, given more input, past the end
of `D`. -/
theorem gloop_past (D M : ByteArray) (gp : GP) (p : Nat) (hp : p ≤ D.size) {g : GP} {q e : Nat}
    (h : gloop D gp p = .pause g q) (he : gloop (D ++ M) gp p = .body e) : D.size < e := by
  have hs : D.size ≤ (D ++ M).size := by rw [ByteArray.size_append]; omega
  rw [gloop_eq] at h he
  match hg : gpass D gp p with
  | .inl r =>
    rw [hg] at h
    dsimp only at h
    subst h
    obtain ⟨hb, hn⟩ := gpass_past D M hp hg
    match hg' : gpass (D ++ M) gp p with
    | .inl r' =>
      rw [hg'] at he
      dsimp only at he
      subst he
      exact absurd hg' (hb e)
    | .inr (g', q') =>
      rw [hg'] at he
      exact Nat.lt_of_lt_of_le (hn g' q' hg') (gloop_ge _ g' q' (gpass_le (Nat.le_trans hp hs) hg') he)
  | .inr (g', q') =>
    rw [hg] at h
    rw [gpass_settled D M hp (fun _ _ e => by rw [hg] at e; cases e), hg] at he
    exact gloop_past D M g' q' (gpass_le hp hg) h he
termination_by rank gp
decreasing_by exact gpass_rank hg

/-- The blocks from byte `p`, on input that ends before them, are short of it. -/
theorem rest_short_at {x : ByteArray} (w p : Nat) (h : x.size ≤ p) :
    Zlib.Resume.rest ⟨x, w⟩ ⟨p * 8, .empty⟩ = .error .truncated ⟨p * 8 + 1, .empty⟩ := by
  rw [Zlib.Resume.rest_run, Dec.bind_run, Zlib.Canonical.bit_trunc _ _ (by show ¬ p * 8 / 8 < x.size; omega)]

/-- Past a header that ends at byte `p` of `P ++ input`, `grun` on `P` and a
prefix of `input` is the member's body from byte `p`, except where that body is
out of input before it wrote anything. -/
theorem grun_body {w : Nat} {P input : ByteArray} {p : Nat} (hp : gloop (P ++ input) .head 0 = .body p) (j : Nat)
    (hj : j ≤ input.size)
    (hne : ∀ pos, bodyRun w P p (input.extract 0 j) ≠ .error .truncated ⟨pos, .empty⟩) :
    grun w (P ++ input.extract 0 j) = bodyRun w P p (input.extract 0 j) := by
  have hsplit : P ++ input.extract 0 j ++ input.extract j input.size = P ++ input := by
    rw [ByteArray.append_assoc, extract_split _ hj]
  obtain ⟨hpause, hset⟩ := gloop_append (P ++ input.extract 0 j) (input.extract j input.size) .head 0 (Nat.zero_le _)
  unfold grun bodyRun
  rcases hx : gloop (P ++ input.extract 0 j) .head 0 with ⟨g, q⟩ | e | _
  · rw [← hsplit] at hp
    have hlt := gloop_past _ _ .head 0 (Nat.zero_le _) hx hp
    exact absurd (rest_short_at w p (Nat.le_of_lt hlt)) (hne _)
  · rw [hsplit, hp] at hset
    cases (hset (by rw [hx]; intro g q e; cases e)).trans hx
    rfl
  · rw [hsplit, hp] at hset
    cases (hset (by rw [hx]; intro g q e; cases e)).trans hx

/-- Past a header that ends at byte `p` of `P ++ input`, `grun` on it and any
more is the member's body from byte `p`. -/
theorem grun_more {w : Nat} {P input : ByteArray} {p : Nat} (hp : gloop (P ++ input) .head 0 = .body p)
    (m : ByteArray) : grun w (P ++ input ++ m) = bodyRun w P p (input ++ m) := by
  unfold grun bodyRun
  rw [gloop_prefix m (by rw [hp]; intro g q e; cases e), hp, ByteArray.append_assoc]

/-! ## A member before and past its header -/

/-- A member paused in its header is paused under any frontier further on. -/
theorem _root_.TranslatedInflateGzipPiece.PausedG.base_le {data : ByteArray} {gp : GP} {c Q : Nat} {o : Output}
    {base base' : Nat} {E : List (Nat × Nat)} {z : IS} {mem : Mem} (h : PausedG data gp c Q o base E z mem)
    (hb : base ≤ base') : PausedG data gp c Q o base' E z mem := by
  obtain ⟨bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17⟩ := h
  exact ⟨bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16,
    TranslatedInflateWindow.OutG.base_le h17 hb⟩

/-- A gzip member under a window of `w`, fed `P` and returning `Y`, its frontier
past `fb`: paused in its header, having returned nothing, or past a header that
ends in `P`, fed as `Fed` says under `grun w`. -/
def FedG (w : Nat) (E : List (Nat × Nat)) (Q fb : Nat) (P Y : ByteArray) (z : IS) (mem : Mem) : Prop :=
  (Y = .empty ∧ ∃ o mx g q, Outq o .empty 0 mx w ∧ PausedG P g q Q o fb E z mem) ∨
  (∃ p, gloop P .head 0 = .body p ∧ Fed .Gzip (grun w) w E Q fb P Y z mem)

theorem FedG.going {w : Nat} {E : List (Nat × Nat)} {Q fb : Nat} {P Y : ByteArray} {z : IS} {mem : Mem}
    (h : FedG w E Q fb P Y z mem) : (z.part == .End) = false := by
  rcases h with ⟨-, _, _, g, _, -, _, _, _, _, _, _, hp, -⟩ | ⟨_, -, hF⟩
  · rw [hp]; cases g <;> rfl
  · exact hF.going

/-- A gzip member fed `P` and not ended holds no whole member: where `grun`
ends on `P`, `P` holds only part of the trailer. -/
theorem FedG.short {w : Nat} {E : List (Nat × Nat)} {Q fb : Nat} {P Y : ByteArray} {z : IS} {mem : Mem}
    {st : Zlib.State} (h : FedG w E Q fb P Y z mem) (hst : grun w P = .ok () st) :
    P.size < (st.pos + 7) / 8 + trLen .Gzip := by
  rcases h with ⟨-, _, _, _, _, -, _, hp, -⟩ | ⟨_, -, hF⟩
  · unfold grun at hst
    rw [hp] at hst
    cases hst
  · exact (hF.short hst).2

/-- A call of `update` on a nonempty piece `p` keeps `FedG` as `FedOut` says,
where `Room` holds of it under the window `w`. -/
theorem FedG.update {w : Nat} {E : List (Nat × Nat)} {Q fb : Nat} {P Y p : ByteArray} {z : IS} {mem : Mem}
    {m F : Nat} (hw : w ≤ 2 ^ 15) (hFo : 2 ^ 31 < F) (h : FedG w E Q fb P Y z mem)
    (hroom : Room w F (grun w) fb P p m) :
    ∃ res mem', «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
        { repr := p.data, start := Int32.ofNat 0, «end» := Int32.ofNat p.size } (Int32.ofNat m) mem F =
        .ok (res, mem') ∧
      FedOut .Gzip (grun w) (FedG w E Q) (nextFb w (grun w) fb P p m) P Y p m res mem' := by
  obtain ⟨hn0, hT, hm, hr, hFd⟩ := hroom
  have hsz : p.size ≤ (P ++ p).size := by simp only [ByteArray.size_append]; omega
  have hd : ∀ j, j < p.size → p.data[0 + j]! = p[j]! := fun j hj => by
    rw [Nat.zero_add]; simp [getElem!_pos, hj]; rfl
  have hb0 : 0 + p.size < 2 ^ 30 := by omega
  have hr0 : 0 + p.size ≤ p.data.size := by simp
  rcases h with ⟨rfl, o, mx, g, q, oq, hP⟩ | ⟨p0, hp0, hF⟩
  · have hle : fb + p.size * wide (P ++ p).size + 8 * (min (allowed 0 m) (specOut (grun w) (P ++ p)) + 273) + 1024 +
        wide (3 * w + 273) ≤ nextFb w (grun w) fb P p m :=
      frontier_mono (Nat.le_refl _) (by unfold allowed; omega)
    obtain ⟨⟨res, z'⟩, mem', e, hco⟩ := update_gzip_ok (L := specOut (grun w) (P ++ p)) p.data 0 hd hb0 hr0 hn0
      hT hP oq hw hm (Nat.le_refl _) (Nat.lt_of_le_of_lt hle hr) hFd hFo
    rw [Nat.zero_add] at e
    refine ⟨_, mem', e, ?_⟩
    rcases hco with ⟨rfl, g', q', hP'⟩ | ⟨hf, ⟨er, rfl, hne⟩, hfl⟩ | ⟨p1, hp1, hc⟩
    · exact .inl ⟨.empty, rfl, rfl, .inl ⟨ByteArray.empty_append, _, _, g', q', Outq.allow oq 0 m (by decide),
        hP'.base_le hle⟩⟩
    · refine ⟨p.size, Nat.le_refl _, .inl ⟨hne, ?_⟩, hfl⟩
      rw [ByteArray.extract_zero_size]
      unfold grun
      rw [hf]
      intro h; cases h
    · refine FedOut.imp (fun hF => .inr ⟨p1, hp1, hF⟩) ?_
      refine CallOut.fed (D := .empty) (O := .empty) (kept := .empty) (grun_pre w) ByteArray.empty_append.symm
        ByteArray.empty_append.symm (Nat.zero_le _) hw (Outq.allow oq 0 m (by decide))
        (fun j hj hne => ?_) (fun q => ?_) (Nat.sub_zero _).symm hr hc
      · rw [unshift_prepend_empty]; exact grun_body hp1 j hj hne
      · rw [unshift_prepend_empty]; exact grun_more hp1 q
  · obtain ⟨res, mem', e, hfo⟩ := Fed.update (a0 := 0) (grun_pre w) hF hw p.data hd hb0 hr0 hn0 hT hm hr hFd hFo
      (by omega)
    rw [Nat.zero_add] at e
    exact ⟨res, mem', e, FedOut.imp (fun hF' => .inr ⟨p0, by
      rw [gloop_prefix p (by rw [hp0]; intro g q e; cases e), hp0], hF'⟩) hfo⟩

/-! ## A run of calls -/

/-- `InflateStream::new` opens a gzip member paused before its header on no
input, its table block the one block it adds to the heap. -/
theorem new_gzip_ok (wb : Nat) (h8 : 8 ≤ wb) (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat} {fr : Nat}
    (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hF2 : 5800 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) {E : List (Nat × Nat)} (hall : ∀ x ∈ mem.blocks, x ∈ E) :
    ∃ mem' Q fr', fr' ≤ fr + wide 5800 ∧
      «core:deflate/core:deflate/InflateStream::new» .Gzip (Int32.ofNat wb) mem F =
        .ok (openStream .Gzip Q (winOut wb), mem') ∧
      PausedG .empty .head 0 Q (winOut wb) fr' E (openStream .Gzip Q (winOut wb)) mem' := by
  obtain ⟨mem', Q, fr', r2, e, hO⟩ := new_open .Gzip wb h8 h15 mem F h hF hF2 hroom hall
  refine ⟨mem', Q, fr', r2, e, (winOut wb).bytes, gloop_stop (by simp [gpass]), trivial,
    ⟨by simp [openStream, TranslatedDecompress.newStream], by simp, by simp⟩, rfl, rfl, rfl, rfl, rfl, rfl, rfl,
    rfl, rfl, ⟨⟨_, rfl, by simp⟩, ⟨_, rfl, by simp⟩⟩, rfl, rfl, rfl, hO⟩

/-- `InflateStream::update`, fed a gzip member's input in pieces from a stream
`InflateStream::new` opens, decodes as the spec does from all the input, however
it is split: each call returns what the spec writes past what the calls before
it returned, under the window `wb` allows. Where the calls end the member, with
none failing, under the window of 32 KiB (`wb` 15), all they returned is what
`gzipAt` writes from all the pieces. Where `gzipAt` decodes all the pieces, and
each call's `max_output` allows all it writes, no call fails and the calls end
the member, under that window too. `Fits` counts the heap as `update_split`
does. -/
theorem update_split_gzip (wb : Nat) (h8 : 8 ≤ wb) (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat}
    {fr : Nat} (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hFo : 2 ^ 31 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) {E : List (Nat × Nat)} (hall : ∀ x ∈ mem.blocks, x ∈ E)
    (ps : List (ByteArray × Nat))
    (hfits : Fits (Room (2 ^ wb) F (grun (2 ^ wb))) (nextFb (2 ^ wb) (grun (2 ^ wb))) (fr + wide 5800) .empty ps) :
    ∃ Q z mem1 rs z' mem2, «core:deflate/core:deflate/InflateStream::new» .Gzip (Int32.ofNat wb) mem F =
        .ok (z, mem1) ∧ feedAll z ps mem1 F = .ok ((rs, z'), mem2) ∧
      FeedOut .Gzip (grun (2 ^ wb)) (FedG (2 ^ wb) E Q) (nextFb (2 ^ wb) (grun (2 ^ wb))) (fr + wide 5800) .empty
        .empty ps (rs, z') mem2 ∧
      (wb = 15 → z'.part = .End → (∀ r ∈ rs, ∃ o, r = .Ok o) →
        ∃ n, gzipAt (joined ps) 0 = .ok (returned rs, n)) ∧
      (wb = 15 → ∀ out n, gzipAt (joined ps) 0 = .ok (out, n) → (∀ q ∈ ps, out.size ≤ q.2) →
        z'.part = .End ∧ ∀ r ∈ rs, ∃ o, r = .Ok o) := by
  obtain ⟨mem1, Q, fr', hfr, e, hP⟩ := new_gzip_ok wb h8 h15 mem F h hF (by omega) hroom hall
  have hW : 2 ^ wb ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) h15
  have h0 : FedG (2 ^ wb) E Q (fr + wide 5800) .empty .empty (openStream .Gzip Q (winOut wb)) mem1 :=
    .inl ⟨rfl, winOut wb, 0, .head, 0, winOut_outq h15, hP.base_le hfr⟩
  obtain ⟨⟨rs, z'⟩, mem2, e', hfo⟩ := feedAll_ok (fun hz hr => FedG.update hW hFo hz hr) (fun hz => hz.going) ps
    h0 hfits
  refine ⟨Q, _, mem1, rs, z', mem2, e, e', hfo, fun hwb hend hok => ?_, fun hwb out n hz hbound => ?_⟩
  rotate_left
  · subst hwb
    obtain ⟨st, hrun, hout, htr⟩ := gzipAt_grun hz
    subst hout
    rw [← ByteArray.empty_append (b := joined ps)] at hrun htr
    have hok := FeedOut.no_err (grun_ext _) (grun_settled _) (grun_pre _) ps hfo hrun htr hbound
    refine ⟨FeedOut.ended (W := fun x => ∃ st, grun (2 ^ 15) x = .ok () st ∧ TrOk .Gzip x st)
      (fun x y ⟨st, h, htr⟩ => ⟨st, grun_ext _ x st h y, htr.append y⟩) (fun hz ⟨_, h, htr⟩ => ?_) ps hfo
      ⟨st, hrun, htr⟩ hok, hok⟩
    rcases htr with h' | ⟨hq, -⟩
    · cases h'
    · have := hz.short h
      omega
  obtain ⟨st, hrun, hst, hD⟩ := FeedOut.ends (grun_ext _) (fun hz => hz.going) ps hfo hend hok
  rw [ByteArray.empty_append] at hrun hst hD
  subst hwb
  exact ⟨_, by rw [grun_gzipAt hrun hD, hst]⟩

end TranslatedInflateFeedGzip
