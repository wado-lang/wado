import TranslatedInflateFeed
import TranslatedInflateHeader

/-!
# A zlib stream fed its input in pieces

`zrun W` is the spec's run of a zlib stream that allows a window of `W`, as a
function of all its input so far: an error where the header is one the spec
rejects, and otherwise the blocks from byte 2 under the window the header
declares, cut to `W`. `FedZ` holds of a zlib stream before its header as
`PausedH` says, and past it as `Fed` says under `zrun W`. A call of `update`
keeps it as `FedOut` says, so `feedAll` follows the stream through all its
pieces, and where the calls end it, all they returned is what `zlibAt` writes.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateOutput TranslatedInflatePiece TranslatedInflateFast
  TranslatedInflateStream TranslatedInflateResume TranslatedInflateUpdate TranslatedInflateOpen TranslatedInflateHeader
  TranslatedInflateFeed

namespace TranslatedInflateFeedZlib

open Zlib.Shift (Result.unshift)
open Zlib.Window (Result.prepend)

/-! ## The spec's run of a zlib stream -/

/-- The blocks from byte 2, on input that ends before them, are short of it. -/
theorem rest_short {x : ByteArray} (w : Nat) (h : x.size ≤ 2) :
    Zlib.Resume.rest ⟨x, w⟩ ⟨16, .empty⟩ = .error .truncated ⟨17, .empty⟩ := by
  rw [Zlib.Resume.rest_run, Dec.bind_run, Zlib.Canonical.bit_trunc _ _ (by show ¬ 16 / 8 < x.size; omega)]

/-- The blocks from byte 2 of `x`, under the window its header allows of `W`. -/
def zrest (W : Nat) (x : ByteArray) : Zlib.Result Unit := Zlib.Resume.rest ⟨x, hdrWin x W⟩ ⟨16, .empty⟩

/-- `x` holds a header the spec rejects. -/
def Rejects (x : ByteArray) : Prop := 2 ≤ x.size ∧ ¬ HdrOk x[0]!.toNat x[1]!.toNat

instance (x : ByteArray) : Decidable (Rejects x) := by unfold Rejects; infer_instance

/-- The spec's run of a zlib stream on `x`, past its header. A header the spec
rejects stops it with an error other than running out of input, which `Fails`
reads no further. Its state is the blocks' either way, so `specOut` counts what
they write. -/
def zrun (W : Nat) (x : ByteArray) : Zlib.Result Unit :=
  if Rejects x then .error .reservedBlockType (Result.state (zrest W x)) else zrest W x

theorem zrun_state (W : Nat) (x : ByteArray) : Result.state (zrun W x) = Result.state (zrest W x) := by
  unfold zrun; split <;> rfl

theorem get_append (x y : ByteArray) {i : Nat} (hi : i < x.size) : (x ++ y)[i]! = x[i]! := by
  rw [TranslatedInflateStored.append_get! _ _ _ (by omega)]
  simp only [hi, ↓reduceIte]

theorem hdrWin_append (x y : ByteArray) (W : Nat) (h : 0 < x.size) : hdrWin (x ++ y) W = hdrWin x W := by
  unfold hdrWin; rw [get_append _ _ h]

theorem rejects_append (x y : ByteArray) (h : 2 ≤ x.size) : Rejects (x ++ y) ↔ Rejects x := by
  unfold Rejects
  rw [get_append _ _ (by omega), get_append _ _ (by omega), ByteArray.size_append]
  exact ⟨fun ⟨_, hb⟩ => ⟨h, hb⟩, fun ⟨_, hb⟩ => ⟨by omega, hb⟩⟩

/-- What `zrun` writes from `x`, it writes as the start of what it writes from
`x` followed by any more, however either run ends. -/
theorem zrun_pre (W : Nat) (x y : ByteArray) :
    ∃ v, (Result.state (zrun W (x ++ y))).out = (Result.state (zrun W x)).out ++ v := by
  rw [zrun_state, zrun_state]
  by_cases hx : x.size = 0
  · refine ⟨(Result.state (zrest W (x ++ y))).out, ?_⟩
    rw [zrest, zrest, rest_short _ (by omega : x.size ≤ 2)]
    exact ByteArray.empty_append.symm
  · rw [zrest, zrest, hdrWin_append _ _ _ (by omega)]
    exact Zlib.Prefix.rest_pre x y _ _

/-- A run of `zrun` that ends ran on a header the spec reads, past it. -/
theorem zrun_ok {W : Nat} {x : ByteArray} {st : Zlib.State} (h : zrun W x = .ok () st) :
    ¬ Rejects x ∧ 2 < x.size ∧ zrest W x = .ok () st := by
  unfold zrun at h
  split at h
  · cases h
  · rename_i hr
    refine ⟨hr, Nat.lt_of_not_le fun hx => ?_, h⟩
    rw [zrest, rest_short _ hx] at h
    cases h

/-- A run of `zrun` that ends within `x` ends the same within `x` followed by
any more. -/
theorem zrun_ext (W : Nat) (x : ByteArray) (st : Zlib.State) (h : zrun W x = .ok () st) (y : ByteArray) :
    zrun W (x ++ y) = .ok () st := by
  obtain ⟨hr, hx, h⟩ := zrun_ok h
  have hr' : ¬ Rejects (x ++ y) := by rwa [rejects_append _ _ (by omega)]
  unfold zrun
  simp only [hr', ↓reduceIte]
  rw [zrest, hdrWin_append _ _ _ (by omega)]
  exact Zlib.Resume.rest_ext.ok h

/-- Where `zrun` ends on `x` with its trailer read as `Done` says, the spec's
zlib stream at byte 0 writes what it wrote and ends past the trailer, if the
window the header declares is one `W` allows. -/
theorem zrun_zlibAt {W : Nat} {x : ByteArray} {st : Zlib.State} {z : IS} (h : zrun W x = .ok () st)
    (hD : Done .Zlib x ((st.pos + 7) / 8) st.out (UInt32.ofNat st.out.size) z) (hw : 2 ^ (x[0]!.toNat / 16 + 8) ≤ W) :
    zlibAt x 0 = .ok (st.out, (st.pos + 7) / 8 + 4) := by
  obtain ⟨hr, hx, h⟩ := zrun_ok h
  have hh : HdrOk x[0]!.toNat x[0 + 1]!.toNat := Classical.not_not.mp fun h' => hr ⟨by omega, h'⟩
  obtain ⟨-, hD | ⟨-, hq, hck⟩⟩ := hD
  · cases hD
  simp only [trLen] at hq
  replace hck : chkOf .Zlib st.out = UInt32.ofNat (u32v x ((st.pos + 7) / 8)) := by
    simp only [trRes] at hck
    by_cases hne : chkOf .Zlib st.out = UInt32.ofNat (u32v x ((st.pos + 7) / 8))
    · exact hne
    · simp [hne] at hck
  rw [zlibAt_run x 0 (by omega) hh, Zlib.Resume.inflateRun_rest]
  rw [zrest, hdrWin, Nat.min_eq_left hw] at h
  simp only [Nat.zero_add, h, u32be_ok x _ hq, chkOf] at hck ⊢
  simp [← hck, bind, Except.bind, pure, Except.pure]

/-- A run of `zrun` that fails within `x` for a reason other than running out
of it fails within `x` followed by any more. -/
theorem zrun_settled (W : Nat) (x y : ByteArray) (e : Error) (s : Zlib.State) (h : zrun W x = .error e s)
    (ht : e ≠ .truncated) (s' : Zlib.State) : zrun W (x ++ y) ≠ .ok () s' := by
  intro h'
  obtain ⟨hr', -, h'⟩ := zrun_ok h'
  unfold zrun at h
  split at h
  · rename_i hr
    exact hr' ((rejects_append _ _ hr.1).mpr hr)
  · by_cases hx : x.size ≤ 2
    · rw [zrest, rest_short _ hx] at h
      cases h
      exact ht rfl
    rw [zrest] at h
    have hi : inflateRun x 2 (hdrWin x W) = .error e s := by rw [Zlib.Resume.inflateRun_rest]; exact h
    have hf : e ≠ .outOfFuel := fun hf => (Zlib.Fuel.inflateAt_fuel x 2 (hdrWin x W)).1 (by simp [inflateAt, hi, hf])
    rw [zrest, hdrWin_append _ _ _ (by omega), Zlib.Resume.rest_ext x y _ _ (by rw [h]; exact ⟨ht, hf⟩), h] at h'
    cases h'

/-- Where the spec's zlib stream at byte 0 of `x` decodes, under a window its
header declares within `W`, `zrun` ends on `x` with what it wrote and the
trailer past it whole and checking. -/
theorem zlibAt_zrun {W : Nat} {x out : ByteArray} {n : Nat} (h : zlibAt x 0 = .ok (out, n))
    (hw : 2 ^ (x[0]!.toNat / 16 + 8) ≤ W) : ∃ st, zrun W x = .ok () st ∧ st.out = out ∧ TrOk .Zlib x st := by
  have h2 : 0 + 2 ≤ x.size := by have := TranslatedDecompress.zlibAt_bounds h; omega
  have hh : HdrOk x[0]!.toNat x[0 + 1]!.toNat := Classical.byContradiction fun hb => zlibAt_bad x 0 h2 hb _ h
  rw [zlibAt_run x 0 h2 hh] at h
  rcases hR : inflateRun x (0 + 2) (2 ^ (x[0]!.toNat / 16 + 8)) with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;>
    simp only [hR, reduceCtorEq] at h
  simp only [bind, Except.bind] at h
  rcases hu : u32be x ((st.pos + 7) / 8) with e | v <;> simp only [hu, reduceCtorEq] at h
  have h4 := TranslatedDecompress.u32be_end hu
  rw [u32be_ok x _ h4] at hu
  cases hu
  split at h
  · cases h
  rename_i hc
  cases h
  refine ⟨st, ?_, rfl, .inr ⟨h4, ?_⟩⟩
  · unfold zrun
    simp only [show ¬ Rejects x from fun hr => hr.2 hh, ↓reduceIte]
    rw [Nat.zero_add, Zlib.Resume.inflateRun_rest] at hR
    rw [zrest, hdrWin, Nat.min_eq_left hw]
    exact hR
  · simp only [bne_iff_ne, ne_eq, Decidable.not_not] at hc
    simp [trRes, chkOf, hc]

/-! ## A stream before and past its header -/

theorem _root_.TranslatedInflatePiece.PausedH.base_le {data : ByteArray} {Q : Nat} {o : Output} {base base' W : Nat}
    {E : List (Nat × Nat)} {z : IS} {mem : Mem} (h : PausedH data Q o base W E z mem) (hb : base ≤ base') :
    PausedH data Q o base' W E z mem := by
  obtain ⟨bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15⟩ := h
  exact ⟨bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14,
    TranslatedInflateWindow.OutG.base_le h15 hb⟩

/-- A zlib stream that allows a window of `W`, fed `P` and returning `Y`, its
frontier past `fb`: paused before its header, having returned nothing, or past a
header the spec reads, fed as `Fed` says under `zrun W` and the window the
header allows. -/
def FedZ (W : Nat) (E : List (Nat × Nat)) (Q fb : Nat) (P Y : ByteArray) (z : IS) (mem : Mem) : Prop :=
  (Y = .empty ∧ ∃ o mx, Outq o .empty 0 mx W ∧ PausedH P Q o fb W E z mem) ∨
  (2 ≤ P.size ∧ HdrOk P[0]!.toNat P[1]!.toNat ∧ Fed .Zlib (zrun W) (hdrWin P W) E Q fb P Y z mem)

theorem FedZ.going {W : Nat} {E : List (Nat × Nat)} {Q fb : Nat} {P Y : ByteArray} {z : IS} {mem : Mem}
    (h : FedZ W E Q fb P Y z mem) : (z.part == .End) = false := by
  rcases h with ⟨-, _, _, -, _, _, _, _, hp, -⟩ | ⟨-, -, hF⟩
  · rw [hp]; rfl
  · exact hF.going

/-- A zlib stream fed `P` and not ended holds no whole stream: where `zrun` ends
on `P`, `P` holds only part of the trailer. -/
theorem FedZ.short {W : Nat} {E : List (Nat × Nat)} {Q fb : Nat} {P Y : ByteArray} {z : IS} {mem : Mem}
    {st : Zlib.State} (h : FedZ W E Q fb P Y z mem) (hst : zrun W P = .ok () st) :
    P.size < (st.pos + 7) / 8 + trLen .Zlib := by
  rcases h with ⟨-, _, _, -, _, hs, -⟩ | ⟨-, -, hF⟩
  · have := (zrun_ok hst).2.1
    omega
  · exact (hF.short hst).2

theorem unshift_prepend_empty (r : Zlib.Result Unit) : Result.unshift .empty (Result.prepend .empty r) = r := by
  cases r <;> simp [Result.unshift, Result.prepend]

/-- A call of `update` on a nonempty piece `p` keeps `FedZ` as `FedOut` says,
where `Room` holds of it under the window `W`. -/
theorem FedZ.update {W : Nat} {E : List (Nat × Nat)} {Q fb : Nat} {P Y p : ByteArray} {z : IS} {mem : Mem}
    {m F : Nat} (hW : W ≤ 2 ^ 15) (hFo : 2 ^ 31 < F) (h : FedZ W E Q fb P Y z mem)
    (hroom : Room W F (zrun W) fb P p m) :
    ∃ res mem', «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
        { repr := p.data, start := Int32.ofNat 0, «end» := Int32.ofNat p.size } (Int32.ofNat m) mem F =
        .ok (res, mem') ∧
      FedOut .Zlib (zrun W) (FedZ W E Q) (nextFb W (zrun W) fb P p m) P Y p m res mem' := by
  obtain ⟨hn0, hT, hm, hr, hFd⟩ := hroom
  have hsz : p.size ≤ (P ++ p).size := by simp only [ByteArray.size_append]; omega
  have hd : ∀ j, j < p.size → p.data[0 + j]! = p[j]! := fun j hj => by
    rw [Nat.zero_add]; simp [getElem!_pos, hj]; rfl
  have hb0 : 0 + p.size < 2 ^ 30 := by omega
  have hr0 : 0 + p.size ≤ p.data.size := by simp
  rcases h with ⟨rfl, o, mx, oq, hP⟩ | ⟨h2, hh, hF⟩
  · have hle : fb + p.size * wide (P ++ p).size + 8 * (min (allowed 0 m) (specOut (zrun W) (P ++ p)) + 273) + 1024 +
        wide (3 * W + 273) ≤ nextFb W (zrun W) fb P p m :=
      frontier_mono (Nat.le_refl _) (by unfold allowed; omega)
    obtain ⟨⟨res, z'⟩, mem', e, hco⟩ := update_header_ok (L := specOut (zrun W) (P ++ p)) p.data 0 hd hb0 hr0 hn0
      hT hP oq hm (by unfold specOut; rw [zrun_state]; exact Nat.le_refl _) (Nat.lt_of_le_of_lt hle hr) hFd hFo
    rw [Nat.zero_add] at e
    refine ⟨_, mem', e, ?_⟩
    rcases hco with ⟨-, rfl, hP'⟩ | ⟨h2, hbad, ⟨er, rfl, hne⟩, hf⟩ | ⟨h2, hh, hc⟩
    · exact .inl ⟨.empty, rfl, rfl, .inl ⟨ByteArray.empty_append, _, _, Outq.allow oq 0 m (by decide),
        hP'.base_le hle⟩⟩
    · refine ⟨p.size, Nat.le_refl _, .inl ⟨hne, ?_⟩, hf⟩
      have hrj : Rejects (P ++ p) := ⟨h2, hbad⟩
      rw [ByteArray.extract_zero_size, zrun]
      simp only [hrj, ↓reduceIte]
      intro h; cases h
    · have hw : hdrWin (P ++ p) W ≤ W := Nat.min_le_right _ _
      refine FedOut.imp (fun hF => .inr ⟨h2, hh, Fed.base_le hF (nextFb_mono _ _ _ _ _ hw)⟩) ?_
      refine CallOut.fed (D := .empty) (O := .empty) (kept := .empty) (zrun_pre W) ByteArray.empty_append.symm
        ByteArray.empty_append.symm (Nat.zero_le _) (Nat.le_trans hw hW)
        ((Outq.allow oq 0 m (by decide)).withWin hw) (fun j hj _ => ?_) (fun q => ?_) (Nat.sub_zero _).symm
        (Nat.lt_of_le_of_lt (nextFb_mono _ _ _ _ _ hw) hr) hc
      · have hn : ¬ Rejects (P ++ p.extract 0 j) := fun ⟨h2', hb⟩ => hb ((hdrOk_prefix P p j h2').mpr hh)
        rw [unshift_prepend_empty, zrun]
        simp only [hn, ↓reduceIte]
        rw [zrest]
        by_cases h0 : 0 < (P ++ p.extract 0 j).size
        · rw [hdrWin_prefix _ _ _ _ h0]
        · rw [rest_short _ (by omega), rest_short _ (by omega)]
      · have hn : ¬ Rejects (P ++ p ++ q) := by rw [rejects_append _ _ h2]; exact fun ⟨_, hb⟩ => hb hh
        rw [unshift_prepend_empty, zrun]
        simp only [hn, ↓reduceIte]
        rw [zrest, hdrWin_append _ _ _ (by omega), ByteArray.append_assoc]
  · have hw : hdrWin P W ≤ W := Nat.min_le_right _ _
    obtain ⟨res, mem', e, hfo⟩ := Fed.update (a0 := 0) (zrun_pre W) hF (Nat.le_trans hw hW) p.data hd hb0
      hr0 hn0 hT hm (Nat.lt_of_le_of_lt (nextFb_mono _ _ _ _ _ hw) hr) hFd hFo (by omega)
    rw [Nat.zero_add] at e
    refine ⟨res, mem', e, FedOut.imp (fun hF' => .inr ⟨?_, ?_, ?_⟩) hfo⟩
    · simp only [ByteArray.size_append]; omega
    · rwa [get_append _ _ (by omega), get_append _ _ (by omega)]
    · rw [hdrWin_append _ _ _ (by omega)]
      exact Fed.base_le hF' (nextFb_mono _ _ _ _ _ hw)

/-! ## A run of calls -/

/-- `InflateStream::update`, fed a zlib stream's input in pieces from a stream
`InflateStream::new` opens, decodes as the spec does from all the input, however
it is split: each call returns what the spec writes past what the calls before
it returned, and where the calls end the stream, with none failing, all they
returned is what `zlibAt` writes from all the pieces, wherever the window the
header declares is one `wb` allows. Where `zlibAt` decodes all the pieces under
such a window, and each call's `max_output` allows all it writes, no call fails
and the calls end the stream. `Fits` counts the heap as `update_split` does. -/
theorem update_split_zlib (wb : Nat) (h8 : 8 ≤ wb) (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat}
    {fr : Nat} (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hFo : 2 ^ 31 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) {E : List (Nat × Nat)} (hall : ∀ x ∈ mem.blocks, x ∈ E)
    (ps : List (ByteArray × Nat))
    (hfits : Fits (Room (2 ^ wb) F (zrun (2 ^ wb))) (nextFb (2 ^ wb) (zrun (2 ^ wb))) (fr + wide 5800) .empty ps) :
    ∃ Q z mem1 rs z' mem2, «core:deflate/core:deflate/InflateStream::new» .Zlib (Int32.ofNat wb) mem F =
        .ok (z, mem1) ∧ feedAll z ps mem1 F = .ok ((rs, z'), mem2) ∧
      FeedOut .Zlib (zrun (2 ^ wb)) (FedZ (2 ^ wb) E Q) (nextFb (2 ^ wb) (zrun (2 ^ wb))) (fr + wide 5800) .empty
        .empty ps (rs, z') mem2 ∧
      (z'.part = .End → (∀ r ∈ rs, ∃ o, r = .Ok o) → (joined ps)[0]!.toNat / 16 + 8 ≤ wb →
        ∃ n, zlibAt (joined ps) 0 = .ok (returned rs, n)) ∧
      (∀ out n, zlibAt (joined ps) 0 = .ok (out, n) → (joined ps)[0]!.toNat / 16 + 8 ≤ wb →
        (∀ q ∈ ps, out.size ≤ q.2) → z'.part = .End ∧ ∀ r ∈ rs, ∃ o, r = .Ok o) := by
  obtain ⟨mem1, Q, fr', hfr, e, hP⟩ := new_zlib_ok wb h8 h15 mem F h hF (by omega) hroom hall
  have hW : 2 ^ wb ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) h15
  have h0 : FedZ (2 ^ wb) E Q (fr + wide 5800) .empty .empty (TranslatedDecompress.newStream .Zlib Q (winOut wb))
      mem1 := .inl ⟨rfl, winOut wb, 0, winOut_outq h15, hP.base_le hfr⟩
  obtain ⟨⟨rs, z'⟩, mem2, e', hfo⟩ := feedAll_ok (fun hz hr => FedZ.update hW hFo hz hr) (fun hz => hz.going) ps
    h0 hfits
  refine ⟨Q, _, mem1, rs, z', mem2, e, e', hfo, fun hend hok hwb => ?_, fun out n hz hwb hbound => ?_⟩
  rotate_left
  · obtain ⟨st, hrun, hout, htr⟩ := zlibAt_zrun hz (Nat.pow_le_pow_right (by decide) hwb)
    subst hout
    rw [← ByteArray.empty_append (b := joined ps)] at hrun htr
    have hok := FeedOut.no_err (zrun_ext _) (zrun_settled _) (zrun_pre _) ps hfo hrun htr hbound
    refine ⟨FeedOut.ended (W := fun x => ∃ st, zrun (2 ^ wb) x = .ok () st ∧ TrOk .Zlib x st)
      (fun x y ⟨st, h, htr⟩ => ⟨st, zrun_ext _ x st h y, htr.append y⟩) (fun hz ⟨_, h, htr⟩ => ?_) ps hfo
      ⟨st, hrun, htr⟩ hok, hok⟩
    rcases htr with h' | ⟨hq, -⟩
    · cases h'
    · have := hz.short h
      omega
  obtain ⟨st, hrun, hst, hD⟩ := FeedOut.ends (zrun_ext _) (fun hz => hz.going) ps hfo hend hok
  rw [ByteArray.empty_append] at hrun hst hD
  exact ⟨_, by rw [zrun_zlibAt hrun hD (Nat.pow_le_pow_right (by decide) hwb), hst]⟩

end TranslatedInflateFeedZlib
