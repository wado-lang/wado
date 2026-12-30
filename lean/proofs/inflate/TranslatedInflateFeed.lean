import TranslatedInflateOpen

/-!
# A raw stream fed its input in pieces

`Fed` is a raw stream after some calls of `update`, tied to the spec's run over
all the input so far: what the calls returned is what the spec writes, and the
stream holds only the input it has yet to decode and the output a match may
still reach back into.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateOutput TranslatedInflatePiece TranslatedInflateFast
  TranslatedInflateUpdate TranslatedInflateOpen

namespace TranslatedInflateFeed

open Zlib.Shift (Result.unshift extract_split)
open Zlib.Window (Result.prepend)

theorem unshift_prepend (D O : ByteArray) (r : Zlib.Result Unit) :
    Result.unshift D (Result.prepend O r) = Result.prepend O (Result.unshift D r) := by
  cases r <;> rfl

theorem prepend_prepend (O O' : ByteArray) (r : Zlib.Result Unit) :
    Result.prepend O (Result.prepend O' r) = Result.prepend (O ++ O') r := by
  cases r <;> simp only [Result.prepend, ByteArray.append_assoc]

theorem unshift_unshift (D D' : ByteArray) (r : Zlib.Result Unit) :
    Result.unshift D (Result.unshift D' r) = Result.unshift (D ++ D') r := by
  cases r <;> simp only [Result.unshift, ByteArray.size_append, Nat.mul_add, Nat.add_assoc, Nat.add_comm (8 * D'.size)]

/-- A raw stream that `update` was fed `P` in pieces, returning `Y`: its
output, from `0`, keeps at most `2 * w` bytes of `Y`, and the spec's run on `P`
and whatever follows it, from the stream's start, is the run the stream pauses
in, past the input `D` and the output `O` it dropped. Its frontier is past `fb`. -/
def Fed (w : Nat) (E : List (Nat × Nat)) (Q fb : Nat) (P Y : ByteArray) (z : IS) (mem : Mem) : Prop :=
  ∃ data c o mx D O run X t kept, P = D ++ data ∧ Y = O ++ kept ∧ kept.size ≤ 2 * w ∧ Outq o .empty 0 mx w ∧
    (∀ more, inflateRun (P ++ more) 0 w = Result.unshift D (Result.prepend O (run more))) ∧
    Paused .Raw data c Q o fb 0 mx w .empty E run X t kept z mem

/-- `InflateStream::new` opens a raw stream fed nothing. -/
theorem new_fed (wb : Nat) (h8 : 8 ≤ wb) (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat} {fr : Nat}
    (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hF2 : 5800 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) {E : List (Nat × Nat)} (hall : ∀ x ∈ mem.blocks, x ∈ E) :
    ∃ mem' Q fr', fr' ≤ fr + wide 5800 ∧
      «core:deflate/core:deflate/InflateStream::new» .Raw (Int32.ofNat wb) mem F =
        .ok (TranslatedDecompress.newStream .Raw Q (winOut wb), mem') ∧
      Fed (2 ^ wb) E Q fr' .empty .empty (TranslatedDecompress.newStream .Raw Q (winOut wb)) mem' := by
  obtain ⟨mem', Q, fr', hfr, e, hP⟩ := new_raw_ok wb h8 h15 mem F h hF hF2 hroom hall
  have hw : 2 ^ wb ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) h15
  refine ⟨mem', Q, fr', hfr, e, .empty, 0, winOut wb, 0, .empty, .empty, _, .empty, 0, .empty, rfl, rfl,
    Nat.zero_le _, ⟨rfl, Nat.le_refl _, rfl, rfl, by omega, by decide⟩, fun more => ?_, hP⟩
  rw [ByteArray.empty_append, Zlib.Resume.inflateRun_rest, Nat.zero_mul]
  cases Zlib.Resume.rest ⟨more, 2 ^ wb⟩ ⟨0, .empty⟩ <;> simp [Result.unshift, Result.prepend]

/-- A failure a run allows, past the output `O` it dropped, is one the run with
`O` put back allows past `O`. -/
theorem fails_shift {R : Zlib.Result Unit} {mx : Nat} {e : «core:deflate/DeflateError»} (D O : ByteArray)
    (hf : Fails R 0 mx e) : Fails (Result.unshift D (Result.prepend O R)) 0 (O.size + mx) e := by
  obtain ⟨hne, h⟩ := hf
  refine ⟨hne, ?_⟩
  cases R with
  | ok a st =>
    obtain ⟨h1, h2⟩ := h
    simp only [Result.unshift, Result.prepend, ErrOk, ByteArray.size_append] at h1 ⊢
    exact ⟨by omega, h2⟩
  | error err st =>
    simp only [Result.unshift, Result.prepend, ErrOk, ByteArray.size_append] at h ⊢
    intro ht
    rcases h ht with h | ⟨h1, h2⟩
    · exact .inl h
    · exact .inr ⟨by omega, h2⟩

theorem frontier_mono {a b b' c c' q : Nat} (hb : b ≤ b') (hc : c ≤ c') :
    a + b + 8 * (c + 273) + 1024 + q ≤ a + b' + 8 * (c' + 273) + 1024 + q := by
  omega

/-- How many bytes the spec writes from `P`, however its run ends. -/
def specOut (w : Nat) (P : ByteArray) : Nat := (Result.state (inflateRun P 0 w)).out.size

/-- The frontier a stream fed `P` and then `input`, with `more` allowed, is
past: its output grows by no more than `more` allows and the spec writes. -/
def nextFb (fb w more : Nat) (P input : ByteArray) : Nat :=
  fb + input.size * wide (P ++ input).size + 8 * (2 * w + min more (specOut w (P ++ input)) + 273) + 1024 +
    wide (3 * w + 273)

theorem out_shift (D O : ByteArray) (r : Zlib.Result Unit) :
    (Result.state (Result.unshift D (Result.prepend O r))).out = O ++ (Result.state r).out := by
  cases r <;> rfl

/-- How a call of `update` on `input`, allowed `more`, leaves a stream fed `P`
that returned `Y`: fed `P ++ input`, all of `input` consumed, its output
returned; or ended where the spec ends on a prefix of `input`, all the spec
wrote returned; or failed where the spec fails, or passes the bound, on one. -/
def FedOut (w : Nat) (E : List (Nat × Nat)) (Q fb : Nat) (P Y input : ByteArray) (more : Nat) :
    Ret × IS → Mem → Prop
  | (.Ok r, z'), mem =>
      (∃ y, r.output = listOf y ∧ r.consumed = Int32.ofNat input.size ∧ Fed w E Q fb (P ++ input) (Y ++ y) z' mem) ∨
      ∃ j st y, j ≤ input.size ∧ inflateRun (P ++ input.extract 0 j) 0 w = .ok () st ∧ st.out = Y ++ y ∧
        r.output = listOf y ∧ z'.part = .End
  | (.Err e, z'), _ => ∃ j, j ≤ input.size ∧
      Fails (inflateRun (P ++ input.extract 0 j) 0 w) 0 (Y.size + more) e ∧ z'.failed = true

/-- A call of `update` on a nonempty `input` leaves a fed stream as `FedOut`
says, where all the input so far stays under 1 GiB and the call's blocks fit
past the frontier. -/
theorem Fed.update {w : Nat} {E : List (Nat × Nat)} {Q fb : Nat} {P Y input : ByteArray} {z : IS} {mem : Mem}
    {more F : Nat} (h : Fed w E Q fb P Y z mem) (hw15 : w ≤ 2 ^ 15)
    (r : Array UInt8) (a0 : Nat) (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!) (hb0 : a0 + input.size < 2 ^ 30)
    (hr : a0 + input.size ≤ r.size) (hn0 : 0 < input.size) (hT : (P ++ input).size < 2 ^ 30)
    (hmore : more < 2 ^ 31) (hroom : nextFb fb w more P input < 2 ^ 32)
    (hFd : 2 * ((P ++ input).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) (hFn : input.size < F) :
    ∃ res mem', «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (Int32.ofNat more) mem F =
        .ok (res, mem') ∧
      FedOut w E Q (nextFb fb w more P input) P Y input more res mem' := by
  obtain ⟨data, c, o, mx, D, O, run, X, t, kept, hPD, hYO, hk2, oq, hrun, hPa⟩ := h
  have hsz : (data ++ input).size ≤ (P ++ input).size := by
    simp only [hPD, ByteArray.size_append]; omega
  have hT' : (data ++ input).size < 2 ^ 30 := by omega
  have hFd' : 2 * ((data ++ input).size * 8 + 2 ^ 16) < F :=
    Nat.lt_of_le_of_lt (Nat.mul_le_mul_left 2 (Nat.add_le_add_right (Nat.mul_le_mul_right 8 hsz) _)) hFd
  have hS : specOut w (P ++ input) = O.size + (Result.state (run input)).out.size := by
    rw [specOut, hrun, out_shift, ByteArray.size_append]
  have hal : min (allowed kept.size more) (specOut w (P ++ input) - O.size) ≤
      2 * w + min more (specOut w (P ++ input)) := by
    unfold allowed; omega
  have hle : fb + input.size * wide (data ++ input).size +
      8 * (min (allowed kept.size more) (specOut w (P ++ input) - O.size) + 273) + 1024 +
      wide (3 * w + 273) ≤ nextFb fb w more P input :=
    frontier_mono (Nat.mul_le_mul_left _ (wide_mono hsz)) hal
  obtain ⟨res, mem', e, hco⟩ := update_ok (.inl rfl) r a0 hd hb0 hr hn0 hT' (.inl hPa) oq hw15 hmore (by omega)
    (Nat.lt_of_le_of_lt hle hroom) hFd' hFo hFn
  refine ⟨res, mem', e, ?_⟩
  obtain ⟨rr | er, z'⟩ := res
  · rcases hco with ⟨c', y, run1, hout, hcons, hr1, hP1⟩ | ⟨j, pos, y, hj, hrj, hout, hdone⟩
    · have hc' : c' ≤ (data ++ input).size := hP1.raw.choose_spec.choose_spec.2.1
      obtain ⟨d, run2, hdc, hr2, hP2⟩ := Live.shift hP1
      have hkk := TranslatedInflateWindow.keptOf_le w (kept ++ y).size
      refine .inl ⟨y, hout, hcons, _, _, _, _, D ++ (data ++ input).extract 0 d,
        O ++ (kept ++ y).extract 0 ((kept ++ y).size - TranslatedInflateWindow.keptOf w (kept ++ y).size), run2, _, _,
        _, ?_, ?_, ?_, Outq.allow oq kept.size more (by omega), fun more' => ?_, (Live.base_le hP2 hle).raw⟩
      · rw [hPD, ByteArray.append_assoc, ByteArray.append_assoc, extract_split _ (by omega)]
      · rw [hYO, ByteArray.append_assoc, ByteArray.append_assoc, extract_split _ (Nat.sub_le _ _)]
      · simp only [ByteArray.size_extract]; omega
      · rw [ByteArray.append_assoc, hrun, hr1, hr2, prepend_prepend, ← unshift_prepend, unshift_unshift]
    · refine .inr ⟨j, ⟨pos + 8 * D.size, O ++ (kept ++ y)⟩, y, hj, by rw [hrun, hrj]; rfl, ?_, hout, hdone.1⟩
      rw [hYO, ByteArray.append_assoc]
  · obtain ⟨j, hj, hE, hf⟩ := hco
    have hE' := fails_shift D O hE.raw
    rw [← hrun] at hE'
    refine ⟨j, hj, ?_, hf⟩
    have hbound : Y.size + min more (2147483647 - 273 - kept.size) = O.size + allowed kept.size more := by
      rw [hYO, ByteArray.size_append, allowed, Nat.add_assoc]
    rw [← hbound] at hE'
    -- The bound is cut only past 2^29, beyond all the spec writes.
    have h29 : min more (specOut w (P ++ input)) < 2 ^ 29 := by
      have := hroom
      unfold nextFb at this
      generalize input.size * wide (P ++ input).size = a at this
      generalize wide (3 * w + 273) = b at this
      omega
    by_cases hm : more < 2 ^ 29
    · rwa [Nat.min_eq_left (by omega : more ≤ 2147483647 - 273 - kept.size)] at hE'
    · have hj' : (Result.state (inflateRun (P ++ input.extract 0 j) 0 w)).out.size ≤ specOut w (P ++ input) := by
        obtain ⟨x, hx⟩ := Zlib.Prefix.inflateRun_prefix (P ++ input.extract 0 j) (input.extract j input.size) 0 w
        rw [ByteArray.append_assoc, ByteArray.extract_append_extract, Nat.zero_min, Nat.max_eq_right hj,
          ByteArray.extract_zero_size] at hx
        have := congrArg ByteArray.size hx
        rw [ByteArray.size_append] at this
        unfold specOut; omega
      exact hE'.rebound (by omega)

/-- `update` called on each piece in turn, each allowed its `more`, until one
fails or ends the stream; the results it returned, and the stream. -/
def feedAll (z : IS) : List (ByteArray × Nat) → M (List Ret × IS)
  | [] => pure ([], z)
  | (p, m) :: ps => do
    let (r, z') ← «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
      { repr := p.data, start := Int32.ofNat 0, «end» := Int32.ofNat p.size } (Int32.ofNat m)
    match r, z'.part with
    | .Ok o, .Body => do
      let (rs, z'') ← feedAll z' ps
      pure (.Ok o :: rs, z'')
    | r, _ => pure ([r], z')

/-- What each piece needs of `Fed.update`, fed after `P` past the frontier `fb`. -/
def Fits (w F : Nat) : Nat → ByteArray → List (ByteArray × Nat) → Prop
  | _, _, [] => True
  | fb, P, (p, m) :: ps => 0 < p.size ∧ (P ++ p).size < 2 ^ 30 ∧ m < 2 ^ 31 ∧ nextFb fb w m P p < 2 ^ 32 ∧
      2 * ((P ++ p).size * 8 + 2 ^ 16) < F ∧ Fits w F (nextFb fb w m P p) (P ++ p) ps

/-- How `feedAll` leaves a stream fed `P` that returned `Y`, given its pieces:
each call but the last returns the output `y` of all its piece and goes on; and
the stream fed them all, or the last call ended it where the spec ends, all
the spec wrote returned, or failed where the spec fails or passes the bound. -/
def FeedOut (w : Nat) (E : List (Nat × Nat)) (Q : Nat) : Nat → ByteArray → ByteArray → List (ByteArray × Nat) →
    List Ret × IS → Mem → Prop
  | fb, P, Y, [], (rs, z), mem => rs = [] ∧ Fed w E Q fb P Y z mem
  | fb, P, Y, (p, m) :: ps, (rs, z), mem => ∃ r rs', rs = r :: rs' ∧ match r with
    | .Ok o => ∃ y, o.output = listOf y ∧
        ((o.consumed = Int32.ofNat p.size ∧ FeedOut w E Q (nextFb fb w m P p) (P ++ p) (Y ++ y) ps (rs', z) mem) ∨
        rs' = [] ∧ z.part = .End ∧ ∃ j st, j ≤ p.size ∧ inflateRun (P ++ p.extract 0 j) 0 w = .ok () st ∧
          st.out = Y ++ y)
    | .Err e => rs' = [] ∧ z.failed = true ∧ ∃ j, j ≤ p.size ∧
        Fails (inflateRun (P ++ p.extract 0 j) 0 w) 0 (Y.size + m) e

theorem Fed.part {w : Nat} {E : List (Nat × Nat)} {Q fb : Nat} {P Y : ByteArray} {z : IS} {mem : Mem}
    (h : Fed w E Q fb P Y z mem) : z.part = .Body :=
  let ⟨_, _, _, _, _, _, _, _, _, _, _, _, _, _, _, hP⟩ := h
  hP.choose_spec.choose_spec.2.2.2.2.2.1

/-- `feedAll` leaves a fed stream as `FeedOut` says, wherever its pieces `Fits`. -/
theorem feedAll_ok {w : Nat} {E : List (Nat × Nat)} {Q F : Nat} (hw15 : w ≤ 2 ^ 15) (hFo : 2 ^ 31 < F) :
    ∀ (ps : List (ByteArray × Nat)) {fb : Nat} {P Y : ByteArray} {z : IS} {mem : Mem}, Fed w E Q fb P Y z mem →
      Fits w F fb P ps → ∃ res mem', feedAll z ps mem F = .ok (res, mem') ∧ FeedOut w E Q fb P Y ps res mem'
  | [], _, _, _, _, _, h, _ => ⟨([], _), _, rfl, rfl, h⟩
  | (p, m) :: ps, fb, P, Y, z, mem, h, ⟨hn0, hT, hm, hroom, hFd, hfits⟩ => by
    have hsz : p.size ≤ (P ++ p).size := by simp only [ByteArray.size_append]; omega
    obtain ⟨res, mem', e, hfo⟩ := Fed.update (a0 := 0) h hw15 p.data
      (fun j hj => by rw [Nat.zero_add]; simp [getElem!_pos, hj]; rfl) (by omega) (by simp) hn0 hT hm hroom hFd hFo (by omega)
    rw [Nat.zero_add] at e
    simp only [feedAll]
    rw [bind_ok _ _ _ _ _ _ e]
    obtain ⟨rr | er, z'⟩ := res
    · rcases hfo with ⟨y, hout, hcons, hF'⟩ | ⟨j, st, y, hj, hrun, hst, hout, hpart⟩
      · obtain ⟨res', mem'', e', hfo'⟩ := feedAll_ok hw15 hFo ps hF' hfits
        simp only [Fed.part hF']
        rw [bind_ok _ _ _ _ _ _ e']
        exact ⟨_, _, rfl, _, _, rfl, y, hout, .inl ⟨hcons, hfo'⟩⟩
      · simp only [hpart]
        exact ⟨_, _, rfl, _, _, rfl, y, hout, .inr ⟨rfl, hpart, j, st, hj, hrun, hst⟩⟩
    · obtain ⟨j, hj, hE, hf⟩ := hfo
      exact ⟨_, _, rfl, _, _, rfl, rfl, hf, j, hj, hE⟩

/-- The pieces, one after another. -/
def joined : List (ByteArray × Nat) → ByteArray
  | [] => .empty
  | (p, _) :: ps => p ++ joined ps

/-- What the results returned, one after another. -/
def returned : List Ret → ByteArray
  | [] => .empty
  | .Ok o :: rs => ⟨o.output.repr⟩ ++ returned rs
  | .Err _ :: rs => returned rs

/-- Where `feedAll` ended the stream, no call failing, it returned what the
spec writes from all the pieces, whatever follows the stream's end in them. -/
theorem FeedOut.ends {w : Nat} {E : List (Nat × Nat)} {Q : Nat} :
    ∀ (ps : List (ByteArray × Nat)) {fb : Nat} {P Y : ByteArray} {rs : List Ret} {z : IS} {mem : Mem},
      FeedOut w E Q fb P Y ps (rs, z) mem → z.part = .End → (∀ r ∈ rs, ∃ o, r = .Ok o) →
      ∃ st, inflateRun (P ++ joined ps) 0 w = .ok () st ∧ st.out = Y ++ returned rs
  | [], _, _, _, _, _, _, ⟨_, hF⟩, hend, _ => by rw [Fed.part hF] at hend; cases hend
  | (p, m) :: ps, fb, P, Y, rs, z, mem, ⟨r, rs', hrs, hr⟩, hend, hok => by
    subst hrs
    match r, hr with
    | .Ok o, ⟨y, hout, .inl ⟨_, hfo⟩⟩ =>
      obtain ⟨st, hrun, hst⟩ := FeedOut.ends ps hfo hend fun r hr => hok r (List.mem_cons_of_mem _ hr)
      refine ⟨st, by rw [joined, ← ByteArray.append_assoc]; exact hrun, ?_⟩
      rw [hst, returned, hout]
      exact (ByteArray.append_assoc ..)
    | .Ok o, ⟨y, hout, .inr ⟨hnil, _, j, st, hj, hrun, hst⟩⟩ =>
      subst hnil
      refine ⟨st, ?_, by rw [hst, returned, returned, hout, ByteArray.append_empty]; rfl⟩
      have h := Zlib.Extend.inflateRun_append _ (p.extract j p.size ++ joined ps) 0 w st hrun
      rwa [ByteArray.append_assoc, ← ByteArray.append_assoc (a := p.extract 0 j), extract_split _ hj] at h
    | .Err e, _ => obtain ⟨o, ho⟩ := hok _ List.mem_cons_self; cases ho

theorem nextFb_mono {fb fb' w m : Nat} {P p : ByteArray} (h : fb ≤ fb') : nextFb fb w m P p ≤ nextFb fb' w m P p := by
  unfold nextFb
  generalize p.size * wide (P ++ p).size = a
  omega

theorem Fits.mono {w F : Nat} : ∀ (ps : List (ByteArray × Nat)) {fb fb' : Nat} {P : ByteArray}, fb ≤ fb' →
    Fits w F fb' P ps → Fits w F fb P ps
  | [], _, _, _, _, _ => trivial
  | (_, _) :: ps, _, _, _, h, ⟨h1, h2, h3, h4, h5, h6⟩ =>
    ⟨h1, h2, h3, Nat.lt_of_le_of_lt (nextFb_mono h) h4, h5, Fits.mono ps (nextFb_mono h) h6⟩

/-- `InflateStream::update`, fed a raw stream's input in pieces from a stream
`InflateStream::new` opens, decodes as the spec does from all the input, however
it is split: each call returns what the spec writes past what the calls before
it returned, and where the calls end the stream, with none failing, all they
returned is what `inflateAt` writes from all the pieces. `Fits` counts eight
bytes of heap for each byte a call may write, the fewer of what its
`max_output` allows and what the spec writes from all the input so far, so it
admits any `max_output`, `update`'s default of `i32::MAX` among them. -/
theorem update_split (wb : Nat) (h8 : 8 ≤ wb) (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat} {fr : Nat}
    (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hFo : 2 ^ 31 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) {E : List (Nat × Nat)} (hall : ∀ x ∈ mem.blocks, x ∈ E)
    (ps : List (ByteArray × Nat)) (hfits : Fits (2 ^ wb) F (fr + wide 5800) .empty ps) :
    ∃ Q z mem1 fb rs z' mem2, «core:deflate/core:deflate/InflateStream::new» .Raw (Int32.ofNat wb) mem F =
        .ok (z, mem1) ∧ feedAll z ps mem1 F = .ok ((rs, z'), mem2) ∧
      FeedOut (2 ^ wb) E Q fb .empty .empty ps (rs, z') mem2 ∧
      (z'.part = .End → (∀ r ∈ rs, ∃ o, r = .Ok o) →
        ∃ n, inflateAt (joined ps) 0 (2 ^ wb) = .ok (returned rs, n)) := by
  obtain ⟨mem1, Q, fb, hfb, e, hFed⟩ := new_fed wb h8 h15 mem F h hF (by omega) hroom hall
  obtain ⟨⟨rs, z'⟩, mem2, e', hfo⟩ := feedAll_ok (Nat.pow_le_pow_right (by decide) h15) hFo ps hFed
    (Fits.mono ps hfb hfits)
  refine ⟨Q, _, mem1, fb, rs, z', mem2, e, e', hfo, fun hend hok => ?_⟩
  obtain ⟨st, hrun, hst⟩ := FeedOut.ends ps hfo hend hok
  rw [ByteArray.empty_append] at hrun
  rw [ByteArray.empty_append] at hst
  exact ⟨st.pos, by simp only [inflateAt, hrun, hst]⟩

end TranslatedInflateFeed
