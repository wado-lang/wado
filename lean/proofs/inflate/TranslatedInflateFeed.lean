import TranslatedInflateOpen

/-!
# A stream fed its input in pieces

`Fed` is a stream after some calls of `update`, past any header,
tied to a spec run `S` over all the input so far: what the calls returned is
what `S` writes, and the stream holds only the input it has yet to decode and
the output a match may still reach back into. `feedAll` calls `update` on each
piece in turn; `feedAll_ok` follows it from any invariant a call keeps, and
`FeedOut.ends` reads off where the calls end the stream.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateOutput TranslatedInflatePiece TranslatedInflateFast
  TranslatedInflateStream TranslatedInflateUpdate TranslatedInflateOpen TranslatedInflateResume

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

/-! ## Ends and failures, past dropped input -/

theorem u32v_shift (A D : ByteArray) {q : Nat} (hq : q + 4 ≤ D.size) : u32v (A ++ D) (q + A.size) = u32v D q := by
  have g : ∀ i, i < 4 → (A ++ D)[q + A.size + i]! = D[q + i]! := fun i hi => by
    rw [TranslatedInflateStored.append_get! _ _ _ (by omega)]
    simp only [show ¬ q + A.size + i < A.size by omega, ↓reduceIte]
    congr 1
    omega
  simp only [u32v]
  rw [show q + A.size = q + A.size + 0 from rfl, g 0 (by decide), g 1 (by decide), g 2 (by decide),
    g 3 (by decide)]
  rfl

theorem u32v_append (D M : ByteArray) {q : Nat} (hq : q + 4 ≤ D.size) : u32v (D ++ M) q = u32v D q := by
  have g : ∀ i, i < 4 → (D ++ M)[q + i]! = D[q + i]! := fun i hi => by
    rw [TranslatedInflateStored.append_get! _ _ _ (by omega)]
    simp only [show q + i < D.size by omega, ↓reduceIte]
  simp only [u32v]
  rw [show q = q + 0 from rfl, g 0 (by decide), g 1 (by decide), g 2 (by decide), g 3 (by decide)]

theorem lev_shift (A D : ByteArray) {q n : Nat} (hq : q + n ≤ D.size) : lev (A ++ D) (q + A.size) n = lev D q n :=
  digits_congr 8 _ _ n fun i hi => by
    rw [TranslatedInflateStored.append_get! _ _ _ (by omega)]
    simp only [show ¬ q + A.size + i < A.size by omega, ↓reduceIte]
    congr 2
    omega

theorem lev_append (D M : ByteArray) {q n : Nat} (hq : q + n ≤ D.size) : lev (D ++ M) q n = lev D q n :=
  digits_congr 8 _ _ n fun i hi => by
    rw [TranslatedInflateStored.append_get! _ _ _ (by omega)]
    simp only [show q + i < D.size by omega, ↓reduceIte]

theorem trRes_shift (fmt : «core:deflate/Format») (A D : ByteArray) {q : Nat} (hq : q + trLen fmt ≤ D.size)
    (c t : UInt32) : trRes fmt (A ++ D) (q + A.size) c t = trRes fmt D q c t := by
  cases fmt with
  | Raw => rfl
  | Zlib => simp only [trRes, u32v_shift A D hq]
  | Gzip =>
    simp only [trLen] at hq
    simp only [trRes, lev_shift A D (show q + 4 ≤ D.size by omega), show q + A.size + 4 = q + 4 + A.size by omega,
      lev_shift A D (show q + 4 + 4 ≤ D.size by omega)]

theorem trRes_append (fmt : «core:deflate/Format») (D M : ByteArray) {q : Nat} (hq : q + trLen fmt ≤ D.size)
    (c t : UInt32) : trRes fmt (D ++ M) q c t = trRes fmt D q c t := by
  cases fmt with
  | Raw => rfl
  | Zlib => simp only [trRes, u32v_append D M hq]
  | Gzip =>
    simp only [trLen] at hq
    simp only [trRes, lev_append D M (show q + 4 ≤ D.size by omega), lev_append D M (show q + 4 + 4 ≤ D.size by omega)]

theorem pos_shift (pos n : Nat) : (pos + 8 * n + 7) / 8 = (pos + 7) / 8 + n := by omega

theorem _root_.TranslatedInflatePiece.Done.shift {fmt : «core:deflate/Format»} {D : ByteArray} {q : Nat}
    {X : ByteArray} {t : UInt32} {z : IS} (A : ByteArray) (h : Done fmt D q X t z) :
    Done fmt (A ++ D) (q + A.size) X t z := by
  obtain ⟨hp, h | ⟨hz, hq, hck⟩⟩ := h
  · exact ⟨hp, .inl h⟩
  · exact ⟨hp, .inr ⟨hz, by rw [ByteArray.size_append]; omega, by rw [trRes_shift fmt A D hq]; exact hck⟩⟩

theorem _root_.TranslatedInflatePiece.Done.append {fmt : «core:deflate/Format»} {D : ByteArray} {q : Nat}
    {X : ByteArray} {t : UInt32} {z : IS} (M : ByteArray) (h : Done fmt D q X t z) : Done fmt (D ++ M) q X t z := by
  obtain ⟨hp, h | ⟨hz, hq, hck⟩⟩ := h
  · exact ⟨hp, .inl h⟩
  · exact ⟨hp, .inr ⟨hz, by rw [ByteArray.size_append]; omega, by rw [trRes_append fmt D M hq]; exact hck⟩⟩

theorem _root_.TranslatedInflatePiece.Mismatch.shift {fmt : «core:deflate/Format»} {D : ByteArray} {q : Nat}
    {X : ByteArray} {t : UInt32} {e : «core:deflate/DeflateError»} (A : ByteArray) (h : Mismatch fmt D q X t e) :
    Mismatch fmt (A ++ D) (q + A.size) X t e := by
  obtain ⟨hz, hq, hck⟩ := h
  exact ⟨hz, by rw [ByteArray.size_append]; omega, by rw [trRes_shift fmt A D hq]; exact hck⟩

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

theorem out_shift (D O : ByteArray) (r : Zlib.Result Unit) :
    (Result.state (Result.unshift D (Result.prepend O r))).out = O ++ (Result.state r).out := by
  cases r <;> rfl

/-! ## A stream past its header -/

/-- A stream past any header that `update` was fed `P` in pieces, returning
`Y`: its output, from `0`, keeps at most `2 * w` bytes of `Y`, its checksum
and its count of what it wrote cover all of `Y`, and the run `S` on `P` and
whatever follows it is the run the stream pauses in, past the input `D` and the
output `O` it dropped. Its frontier is past `fb`. -/
def Fed (fmt : «core:deflate/Format») (S : Run) (w : Nat) (E : List (Nat × Nat)) (Q fb : Nat) (P Y : ByteArray)
    (z : IS) (mem : Mem) : Prop :=
  ∃ data c o mx D O run kept, P = D ++ data ∧ Y = O ++ kept ∧ kept.size ≤ 2 * w ∧ Outq o .empty 0 mx w ∧
    (∀ more, S (P ++ more) = Result.unshift D (Result.prepend O (run more))) ∧
    Live fmt data c Q o fb 0 mx w .empty E run Y (UInt32.ofNat Y.size) kept z mem

theorem Fed.base_le {fmt : «core:deflate/Format»} {S : Run} {w : Nat} {E : List (Nat × Nat)} {Q fb fb' : Nat}
    {P Y : ByteArray} {z : IS} {mem : Mem} (h : Fed fmt S w E Q fb P Y z mem) (hb : fb ≤ fb') :
    Fed fmt S w E Q fb' P Y z mem :=
  let ⟨data, c, o, mx, D, O, run, kept, h1, h2, h3, h4, h5, h6⟩ := h
  ⟨data, c, o, mx, D, O, run, kept, h1, h2, h3, h4, h5, Live.base_le h6 hb⟩

/-- A live stream has not ended. -/
theorem _root_.TranslatedInflatePiece.Live.going {fmt : «core:deflate/Format»} {data : ByteArray} {c Q : Nat}
    {o : Output} {base s mx w : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray}
    {t : UInt32} {out : ByteArray} {z : IS} {mem : Mem} (h : Live fmt data c Q o base s mx w pre E run0 X t out z mem) :
    (z.part == .End) = false := by
  rcases h with ⟨_, _, _, _, _, _, _, hp, -⟩ | ⟨_, _, _, _, _, _, _, _, _, hp, -⟩ <;> rw [hp] <;> rfl

theorem Fed.going {fmt : «core:deflate/Format»} {S : Run} {w : Nat} {E : List (Nat × Nat)} {Q fb : Nat}
    {P Y : ByteArray} {z : IS} {mem : Mem} (h : Fed fmt S w E Q fb P Y z mem) : (z.part == .End) = false :=
  let ⟨_, _, _, _, _, _, _, _, _, _, _, _, _, hL⟩ := h
  Live.going hL

/-- A stream fed `P` and not ended holds no whole stream: where the spec ends
the blocks on `P`, the format has a trailer and `P` holds only part of it. -/
theorem Fed.short {fmt : «core:deflate/Format»} {S : Run} {w : Nat} {E : List (Nat × Nat)} {Q fb : Nat}
    {P Y : ByteArray} {z : IS} {mem : Mem} {st : Zlib.State} (h : Fed fmt S w E Q fb P Y z mem)
    (hst : S P = .ok () st) : fmt ≠ .Raw ∧ P.size < (st.pos + 7) / 8 + trLen fmt := by
  obtain ⟨data, _, _, _, D, O, run, _, hP, _, _, _, hS, hL⟩ := h
  have := hS .empty
  rw [ByteArray.append_empty, hst] at this
  rcases hL with ⟨_, _, _, _, _, _, _, _, _, _, _, _, _, _, hsh⟩ | ⟨pos, _, hc, hrun, _, hlt, _, hnr, -⟩
  · cases hr : run .empty with
    | ok _ st' => exact absurd hr (hsh st')
    | error _ _ => rw [hr] at this; cases this
  · rw [hrun] at this
    cases this
    refine ⟨hnr, ?_⟩
    rw [hP, ByteArray.size_append]
    dsimp only
    omega

/-- The trailer past the end `st` of the blocks on `T` is whole and checks. -/
def TrOk (fmt : «core:deflate/Format») (T : ByteArray) (st : Zlib.State) : Prop :=
  fmt = .Raw ∨ (st.pos + 7) / 8 + trLen fmt ≤ T.size ∧
    trRes fmt T ((st.pos + 7) / 8) (chkOf fmt st.out) (UInt32.ofNat st.out.size) = .Ok

theorem TrOk.append {fmt : «core:deflate/Format»} {T : ByteArray} {st : Zlib.State} (h : TrOk fmt T st)
    (M : ByteArray) : TrOk fmt (T ++ M) st := by
  rcases h with h | ⟨hq, h⟩
  · exact .inl h
  · exact .inr ⟨by rw [ByteArray.size_append]; omega, by rw [trRes_append _ _ _ hq]; exact h⟩

/-- `InflateStream::new` opens a raw stream fed nothing. -/
theorem new_fed (wb : Nat) (h8 : 8 ≤ wb) (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat} {fr : Nat}
    (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hF2 : 5800 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) {E : List (Nat × Nat)} (hall : ∀ x ∈ mem.blocks, x ∈ E) :
    ∃ mem' Q, «core:deflate/core:deflate/InflateStream::new» .Raw (Int32.ofNat wb) mem F =
        .ok (TranslatedDecompress.newStream .Raw Q (winOut wb), mem') ∧
      Fed .Raw (fun x => inflateRun x 0 (2 ^ wb)) (2 ^ wb) E Q (fr + wide 5800) .empty .empty
        (TranslatedDecompress.newStream .Raw Q (winOut wb)) mem' := by
  obtain ⟨mem', Q, fr', hfr, e, hP⟩ := new_raw_ok wb h8 h15 mem F h hF hF2 hroom hall
  refine ⟨mem', Q, e, .empty, 0, winOut wb, 0, .empty, .empty, _, .empty, rfl, rfl,
    Nat.zero_le _, winOut_outq h15, fun more => ?_,
    Live.base_le (.inl hP) hfr⟩
  dsimp only
  rw [ByteArray.empty_append, Zlib.Resume.inflateRun_rest, Nat.zero_mul]
  cases Zlib.Resume.rest ⟨more, 2 ^ wb⟩ ⟨0, .empty⟩ <;> simp [Result.unshift, Result.prepend]

/-- How many bytes `S` writes from `P`, however its run ends. -/
def specOut (S : Run) (P : ByteArray) : Nat := (Result.state (S P)).out.size

/-- The frontier a stream fed `P` and then `input`, with `more` allowed, is
past: its output grows by no more than `more` allows and `S` writes. -/
def nextFb (w : Nat) (S : Run) (fb : Nat) (P input : ByteArray) (more : Nat) : Nat :=
  fb + input.size * wide (P ++ input).size + 8 * (2 * w + min more (specOut S (P ++ input)) + 273) + 1024 +
    wide (3 * w + 273)

theorem frontier_mono {a b b' c c' q : Nat} (hb : b ≤ b') (hc : c ≤ c') :
    a + b + 8 * (c + 273) + 1024 + q ≤ a + b' + 8 * (c' + 273) + 1024 + q := by
  omega

/-- How a call of `update` on `input`, allowed `more`, leaves a stream that
`I` holds of, fed `P` and returning `Y` under the run `S`: `I` holding of it fed
`P ++ input`, all of `input` consumed, its output returned; or ended where `S`
ends on a prefix of `input`, all `S` wrote returned; or failed as `Bad` allows
on one. -/
def FedOut (fmt : «core:deflate/Format») (S : Run) (I : Nat → ByteArray → ByteArray → IS → Mem → Prop) (fb : Nat)
    (P Y input : ByteArray) (more : Nat) : Ret × IS → Mem → Prop
  | (.Ok r, z'), mem =>
      (∃ y, r.output = listOf y ∧ r.consumed = Int32.ofNat input.size ∧ I fb (P ++ input) (Y ++ y) z' mem) ∨
      ∃ j st y, j ≤ input.size ∧ S (P ++ input.extract 0 j) = .ok () st ∧ st.out = Y ++ y ∧
        r.output = listOf y ∧ Done fmt (P ++ input.extract 0 j) ((st.pos + 7) / 8) st.out (UInt32.ofNat st.out.size) z'
  | (.Err e, z'), _ => ∃ j, j ≤ input.size ∧
      Bad fmt (P ++ input.extract 0 j) (S (P ++ input.extract 0 j)) 0 (Y.size + more) Y Y (UInt32.ofNat Y.size) e ∧
      z'.failed = true

theorem FedOut.imp {fmt : «core:deflate/Format»} {S : Run} {I I' : Nat → ByteArray → ByteArray → IS → Mem → Prop}
    {fb fb' : Nat} {P Y input : ByteArray} {more : Nat} {res : Ret × IS} {mem : Mem}
    (hI : ∀ {Y' z mem}, I fb (P ++ input) Y' z mem → I' fb' (P ++ input) Y' z mem)
    (h : FedOut fmt S I fb P Y input more res mem) :
    FedOut fmt S I' fb' P Y input more res mem := by
  obtain ⟨rr | er, z'⟩ := res
  · rcases h with ⟨y, h1, h2, h3⟩ | h
    · exact .inl ⟨y, h1, h2, hI h3⟩
    · exact .inr h
  · exact h

theorem nextFb_mono {w w' : Nat} (S : Run) (fb : Nat) (P input : ByteArray) (more : Nat) (hw : w ≤ w') :
    nextFb w S fb P input more ≤ nextFb w' S fb P input more := by
  have := wide_mono (show 3 * w + 273 ≤ 3 * w' + 273 by omega)
  unfold nextFb; omega

/-- A run that `Bad` admits is never one out of input before it wrote
anything, since a decoder pauses there instead of failing. -/
theorem _root_.TranslatedInflatePiece.Bad.settled {fmt : «core:deflate/Format»} {D : ByteArray}
    {R : Zlib.Result Unit} {mx : Nat} {out X : ByteArray} {t : UInt32} {e : «core:deflate/DeflateError»}
    (h : Bad fmt D R 0 mx out X t e) (pos : Nat) : R ≠ .error .truncated ⟨pos, .empty⟩ := by
  rintro rfl
  rcases h with ⟨hne, h⟩ | ⟨_, _, h, -⟩
  · rcases h rfl with h | ⟨h, -⟩
    · exact hne h
    · simp at h
  · cases h

/-- How a call of `update` leaves a stream fed `P` under the run `S`, as
`CallOut` says of the stream past the input `D` and the output `O` it dropped:
as `FedOut` says of `Fed`. `S` on `P` and a prefix of `input` where the call's
run is anything but out of input before it wrote anything, or on `P`, `input`
and any more, is the call's run past `D` and `O`. -/
theorem CallOut.fed {fmt : «core:deflate/Format»} {S : Run} {w : Nat} {E : List (Nat × Nat)} {Q fb : Nat}
    {P Y input data D O kept : ByteArray} {o : Output} {more L : Nat} {run0 : Run} {res : Ret × IS}
    {mem : Mem} (hpx : ∀ x y, ∃ v, (Result.state (S (x ++ y))).out = (Result.state (S x)).out ++ v)
    (hPD : P = D ++ data) (hYO : Y = O ++ kept) (hk2 : kept.size ≤ 2 * w) (hw15 : w ≤ 2 ^ 15)
    (oq : Outq o .empty 0 (allowed kept.size more) w)
    (hrunj : ∀ j, j ≤ input.size → (∀ pos, run0 (input.extract 0 j) ≠ .error .truncated ⟨pos, .empty⟩) →
      S (P ++ input.extract 0 j) = Result.unshift D (Result.prepend O (run0 (input.extract 0 j))))
    (hrunm : ∀ m, S (P ++ input ++ m) = Result.unshift D (Result.prepend O (run0 (input ++ m))))
    (hL : L = specOut S (P ++ input) - O.size) (hroom : nextFb w S fb P input more < 2 ^ 32)
    (hco : CallOut fmt data input Q o fb (allowed kept.size more) L w E run0 Y (UInt32.ofNat Y.size) kept res mem) :
    FedOut fmt S (Fed fmt S w E Q) (nextFb w S fb P input more) P Y input more res mem := by
  subst hL
  have hsz : (data ++ input).size ≤ (P ++ input).size := by
    simp only [hPD, ByteArray.size_append]; omega
  have hal : min (allowed kept.size more) (specOut S (P ++ input) - O.size) ≤
      2 * w + min more (specOut S (P ++ input)) := by
    unfold allowed; omega
  have hle : fb + input.size * wide (data ++ input).size +
      8 * (min (allowed kept.size more) (specOut S (P ++ input) - O.size) + 273) + 1024 +
      wide (3 * w + 273) ≤ nextFb w S fb P input more :=
    frontier_mono (Nat.mul_le_mul_left _ (wide_mono hsz)) hal
  obtain ⟨rr | er, z'⟩ := res
  · rcases hco with ⟨c', y, run1, hout, hcons, hr1, hP1⟩ | ⟨j, pos, y, hj, hrj, hout, hdone⟩
    · obtain ⟨d, run2, hdc, hr2, hP2⟩ := Live.shift hP1
      have hc' : d ≤ (data ++ input).size := by
        rcases hP1 with ⟨_, _, _, h, -⟩ | ⟨_, _, _, _, h, -⟩ <;> omega
      have hkk := TranslatedInflateWindow.keptOf_le w (kept ++ y).size
      refine .inl ⟨y, hout, hcons, (data ++ input).extract d (data ++ input).size, c' - d, _, _,
        D ++ (data ++ input).extract 0 d,
        O ++ (kept ++ y).extract 0 ((kept ++ y).size - TranslatedInflateWindow.keptOf w (kept ++ y).size), run2,
        (kept ++ y).extract ((kept ++ y).size - TranslatedInflateWindow.keptOf w (kept ++ y).size) (kept ++ y).size,
        ?_, ?_, ?_, oq, fun more' => ?_, ?_⟩
      · rw [hPD, ByteArray.append_assoc, ByteArray.append_assoc, extract_split _ (by omega)]
      · rw [hYO, ByteArray.append_assoc, ByteArray.append_assoc, extract_split _ (Nat.sub_le _ _)]
      · simp only [ByteArray.size_extract]; omega
      · rw [hrunm, hr1, hr2, prepend_prepend, ← unshift_prepend, unshift_unshift]
      · rw [show (Y ++ y).size = Y.size + y.size from ByteArray.size_append, UInt32.ofNat_add]
        exact Live.base_le hP2 hle
    · refine .inr ⟨j, ⟨pos + 8 * D.size, O ++ (kept ++ y)⟩, y, hj,
      by rw [hrunj j hj (fun _ h => by rw [hrj] at h; cases h), hrj]; rfl, ?_, hout, ?_⟩
      · rw [hYO, ByteArray.append_assoc]
      · show Done fmt _ _ (O ++ (kept ++ y)) (UInt32.ofNat (O ++ (kept ++ y)).size) z'
        rw [pos_shift, hPD, ByteArray.append_assoc, ← ByteArray.append_assoc (a := O), ← hYO, ByteArray.size_append,
          UInt32.ofNat_add]
        exact hdone.shift D
  · obtain ⟨j, hj, hE, hf⟩ := hco
    refine ⟨j, hj, ?_, hf⟩
    have hRj := hrunj j hj hE.settled
    rw [hRj]
    rcases hE with hE | ⟨pos, y, hR, hs, hM⟩
    · refine .inl ?_
      have hE' := fails_shift D O hE
      have hbound : Y.size + min more (2147483647 - 273 - kept.size) = O.size + allowed kept.size more := by
        rw [hYO, ByteArray.size_append, allowed, Nat.add_assoc]
      rw [← hbound] at hE'
      -- The bound is cut only past 2^29, beyond all the spec writes.
      have h29 : min more (specOut S (P ++ input)) < 2 ^ 29 := by
        have := hroom
        unfold nextFb at this
        generalize input.size * wide (P ++ input).size = a at this
        generalize wide (3 * w + 273) = b at this
        omega
      by_cases hm : more < 2 ^ 29
      · rwa [Nat.min_eq_left (by omega : more ≤ 2147483647 - 273 - kept.size)] at hE'
      · have hj' : (Result.state (S (P ++ input.extract 0 j))).out.size ≤ specOut S (P ++ input) := by
          obtain ⟨x, hx⟩ := hpx (P ++ input.extract 0 j) (input.extract j input.size)
          rw [ByteArray.append_assoc, extract_split _ hj] at hx
          have := congrArg ByteArray.size hx
          rw [ByteArray.size_append] at this
          unfold specOut; omega
        rw [hRj] at hj'
        exact hE'.rebound (by omega)
    · refine .inr ⟨pos + 8 * D.size, y, by rw [hR, hYO, ByteArray.append_assoc]; rfl, ?_, ?_⟩
      · rw [hYO, ByteArray.size_append, ByteArray.size_append] at *
        unfold allowed at hs; omega
      · rw [pos_shift, hPD, ByteArray.append_assoc]
        exact hM.shift D

/-- A call of `update` on a nonempty `input` leaves a fed stream as `FedOut`
says, where all the input so far stays under 1 GiB and the call's blocks fit
past the frontier. -/
theorem Fed.update {fmt : «core:deflate/Format»} {S : Run} {w : Nat} {E : List (Nat × Nat)} {Q fb : Nat}
    {P Y input : ByteArray} {z : IS} {mem : Mem} {more F : Nat}
    (hpx : ∀ x y, ∃ v, (Result.state (S (x ++ y))).out = (Result.state (S x)).out ++ v)
    (h : Fed fmt S w E Q fb P Y z mem) (hw15 : w ≤ 2 ^ 15)
    (r : Array UInt8) (a0 : Nat) (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!) (hb0 : a0 + input.size < 2 ^ 30)
    (hr : a0 + input.size ≤ r.size) (hn0 : 0 < input.size) (hT : (P ++ input).size < 2 ^ 30)
    (hmore : more < 2 ^ 31) (hroom : nextFb w S fb P input more < 2 ^ 32)
    (hFd : 2 * ((P ++ input).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) (hFn : input.size < F) :
    ∃ res mem', «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (Int32.ofNat more) mem F =
        .ok (res, mem') ∧
      FedOut fmt S (Fed fmt S w E Q) (nextFb w S fb P input more) P Y input more res mem' := by
  obtain ⟨data, c, o, mx, D, O, run, kept, hPD, hYO, hk2, oq, hrun, hPa⟩ := h
  have hsz : (data ++ input).size ≤ (P ++ input).size := by
    simp only [hPD, ByteArray.size_append]; omega
  have hFd' : 2 * ((data ++ input).size * 8 + 2 ^ 16) < F :=
    Nat.lt_of_le_of_lt (Nat.mul_le_mul_left 2 (Nat.add_le_add_right (Nat.mul_le_mul_right 8 hsz) _)) hFd
  have hS : specOut S (P ++ input) = O.size + (Result.state (run input)).out.size := by
    rw [specOut, hrun, out_shift, ByteArray.size_append]
  have hle : fb + input.size * wide (data ++ input).size +
      8 * (min (allowed kept.size more) (specOut S (P ++ input) - O.size) + 273) + 1024 +
      wide (3 * w + 273) ≤ nextFb w S fb P input more :=
    frontier_mono (Nat.mul_le_mul_left _ (wide_mono hsz)) (by unfold allowed; omega)
  obtain ⟨res, mem', e, hco⟩ := update_ok r a0 hd hb0 hr hn0 (by omega) hPa oq hw15 hmore (by omega)
    (Nat.lt_of_le_of_lt hle hroom) hFd' hFo hFn
  exact ⟨res, mem', e, CallOut.fed hpx hPD hYO hk2 hw15 (Outq.allow oq kept.size more (by omega)) (fun j _ _ => hrun _)
    (fun m => by rw [ByteArray.append_assoc]; exact hrun _) rfl hroom hco⟩

/-! ## A run of calls -/

/-- `update` called on each piece in turn, each allowed its `more`, until one
fails or ends the stream; the results it returned, and the stream. -/
def feedAll (z : IS) : List (ByteArray × Nat) → M (List Ret × IS)
  | [] => pure ([], z)
  | (p, m) :: ps => do
    let (r, z') ← «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
      { repr := p.data, start := Int32.ofNat 0, «end» := Int32.ofNat p.size } (Int32.ofNat m)
    match r with
    | .Ok o =>
      if z'.part == .End then pure ([.Ok o], z') else do
        let (rs, z'') ← feedAll z' ps
        pure (.Ok o :: rs, z'')
    | r => pure ([r], z')

/-- What each piece needs, as `ok` says, fed after `P` past the frontier `fb`,
each moving the frontier as `nx` says. -/
def Fits (ok : Nat → ByteArray → ByteArray → Nat → Prop) (nx : Nat → ByteArray → ByteArray → Nat → Nat) :
    Nat → ByteArray → List (ByteArray × Nat) → Prop
  | _, _, [] => True
  | fb, P, (p, m) :: ps => ok fb P p m ∧ Fits ok nx (nx fb P p m) (P ++ p) ps

/-- What `Fed.update` needs of a piece `p`, allowed `m`, fed after `P` past the
frontier `fb`. -/
def Room (w F : Nat) (S : Run) (fb : Nat) (P p : ByteArray) (m : Nat) : Prop :=
  0 < p.size ∧ (P ++ p).size < 2 ^ 30 ∧ m < 2 ^ 31 ∧ nextFb w S fb P p m < 2 ^ 32 ∧
    2 * ((P ++ p).size * 8 + 2 ^ 16) < F

/-- How `feedAll` leaves a stream that `I` holds of, fed `P` and returning `Y`
under the run `S`, given its pieces: each call but the last returns the output
`y` of all its piece and goes on; and `I` holds of the stream fed them all, or
the last call ended it where `S` ends, all `S` wrote returned, or failed as
`Bad` allows. -/
def FeedOut (fmt : «core:deflate/Format») (S : Run) (I : Nat → ByteArray → ByteArray → IS → Mem → Prop)
    (nx : Nat → ByteArray → ByteArray → Nat → Nat) :
    Nat → ByteArray → ByteArray → List (ByteArray × Nat) → List Ret × IS → Mem → Prop
  | fb, P, Y, [], (rs, z), mem => rs = [] ∧ I fb P Y z mem
  | fb, P, Y, (p, m) :: ps, (rs, z), mem => ∃ r rs', rs = r :: rs' ∧ match r with
    | .Ok o => ∃ y, o.output = listOf y ∧
        ((o.consumed = Int32.ofNat p.size ∧ FeedOut fmt S I nx (nx fb P p m) (P ++ p) (Y ++ y) ps (rs', z) mem) ∨
        rs' = [] ∧ ∃ j st, j ≤ p.size ∧ S (P ++ p.extract 0 j) = .ok () st ∧ st.out = Y ++ y ∧
          Done fmt (P ++ p.extract 0 j) ((st.pos + 7) / 8) st.out (UInt32.ofNat st.out.size) z)
    | .Err e => rs' = [] ∧ z.failed = true ∧ ∃ j, j ≤ p.size ∧
        Bad fmt (P ++ p.extract 0 j) (S (P ++ p.extract 0 j)) 0 (Y.size + m) Y Y (UInt32.ofNat Y.size) e

/-- `feedAll` leaves a stream that `I` holds of as `FeedOut` says, wherever its
pieces `Fits`, given a call on each keeps `I` as `FedOut` says and a stream
`I` holds of has not ended. -/
theorem feedAll_ok {fmt : «core:deflate/Format»} {S : Run} {I : Nat → ByteArray → ByteArray → IS → Mem → Prop}
    {ok : Nat → ByteArray → ByteArray → Nat → Prop} {nx : Nat → ByteArray → ByteArray → Nat → Nat} {F : Nat}
    (hstep : ∀ {fb P Y z mem p m}, I fb P Y z mem → ok fb P p m → ∃ res mem',
      «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
        { repr := p.data, start := Int32.ofNat 0, «end» := Int32.ofNat p.size } (Int32.ofNat m) mem F =
        .ok (res, mem') ∧ FedOut fmt S I (nx fb P p m) P Y p m res mem')
    (hgo : ∀ {fb P Y z mem}, I fb P Y z mem → (z.part == .End) = false) :
    ∀ (ps : List (ByteArray × Nat)) {fb : Nat} {P Y : ByteArray} {z : IS} {mem : Mem}, I fb P Y z mem →
      Fits ok nx fb P ps → ∃ res mem', feedAll z ps mem F = .ok (res, mem') ∧ FeedOut fmt S I nx fb P Y ps res mem'
  | [], _, _, _, _, _, h, _ => ⟨([], _), _, rfl, rfl, h⟩
  | (p, m) :: ps, fb, P, Y, z, mem, h, ⟨hok, hfits⟩ => by
    obtain ⟨res, mem', e, hfo⟩ := hstep h hok
    simp only [feedAll]
    rw [bind_ok _ _ _ _ _ _ e]
    obtain ⟨rr | er, z'⟩ := res
    · rcases hfo with ⟨y, hout, hcons, hF'⟩ | ⟨j, st, y, hj, hrun, hst, hout, hD⟩
      · obtain ⟨res', mem'', e', hfo'⟩ := feedAll_ok (fun h hok => hstep h hok) (fun h => hgo h) ps hF' hfits
        simp only [hgo hF', Bool.false_eq_true, ↓reduceIte]
        rw [bind_ok _ _ _ _ _ _ e']
        exact ⟨_, _, rfl, _, _, rfl, y, hout, .inl ⟨hcons, hfo'⟩⟩
      · simp only [hD.1]
        exact ⟨_, _, rfl, _, _, rfl, y, hout, .inr ⟨rfl, j, st, hj, hrun, hst, hD⟩⟩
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

/-- Where `feedAll` ended the stream, no call failing, it returned what `S`
writes from all the pieces, whatever follows the stream's end in them, and the
stream ended there as `Done` says. -/
theorem FeedOut.ends {fmt : «core:deflate/Format»} {S : Run} {I : Nat → ByteArray → ByteArray → IS → Mem → Prop}
    {nx : Nat → ByteArray → ByteArray → Nat → Nat}
    (hext : ∀ x st, S x = .ok () st → ∀ y, S (x ++ y) = .ok () st)
    (hgo : ∀ {fb P Y z mem}, I fb P Y z mem → (z.part == .End) = false) :
    ∀ (ps : List (ByteArray × Nat)) {fb : Nat} {P Y : ByteArray} {rs : List Ret} {z : IS} {mem : Mem},
      FeedOut fmt S I nx fb P Y ps (rs, z) mem → z.part = .End → (∀ r ∈ rs, ∃ o, r = .Ok o) →
      ∃ st, S (P ++ joined ps) = .ok () st ∧ st.out = Y ++ returned rs ∧
        Done fmt (P ++ joined ps) ((st.pos + 7) / 8) st.out (UInt32.ofNat st.out.size) z
  | [], _, _, _, _, _, _, ⟨_, hF⟩, hend, _ => by
    have := hgo hF
    rw [hend] at this
    cases this
  | (p, m) :: ps, fb, P, Y, rs, z, mem, ⟨r, rs', hrs, hr⟩, hend, hok => by
    subst hrs
    match r, hr with
    | .Ok o, ⟨y, hout, .inl ⟨_, hfo⟩⟩ =>
      obtain ⟨st, hrun, hst, hD⟩ :=
        FeedOut.ends hext (fun h => hgo h) ps hfo hend fun r hr => hok r (List.mem_cons_of_mem _ hr)
      refine ⟨st, by rw [joined, ← ByteArray.append_assoc]; exact hrun, ?_, by
        rw [joined, ← ByteArray.append_assoc]; exact hD⟩
      rw [hst, returned, hout]
      exact (ByteArray.append_assoc ..)
    | .Ok o, ⟨y, hout, .inr ⟨hnil, j, st, hj, hrun, hst, hD⟩⟩ =>
      subst hnil
      have hj' : P ++ p.extract 0 j ++ (p.extract j p.size ++ joined ps) = P ++ joined ((p, m) :: ps) := by
        rw [joined, ByteArray.append_assoc, ← ByteArray.append_assoc (a := p.extract 0 j), extract_split _ hj]
      refine ⟨st, ?_, by rw [hst, returned, returned, hout, ByteArray.append_empty]; rfl, ?_⟩
      · rw [← hj']; exact hext _ _ hrun _
      · rw [← hj']; exact hD.append _
    | .Err e, _ => obtain ⟨o, ho⟩ := hok _ List.mem_cons_self; cases ho

/-- Where `S` ends on all the pieces, writing `st`, the trailer past it checks
(`TrOk`), and each call's `max` allows all of `st`'s output, `feedAll` has no
call fail. It needs a run of `S` that ends, or fails for a reason other than
running out of input, to do the same on more input. -/
theorem FeedOut.no_err {fmt : «core:deflate/Format»} {S : Run} {I : Nat → ByteArray → ByteArray → IS → Mem → Prop}
    {nx : Nat → ByteArray → ByteArray → Nat → Nat} {st : Zlib.State}
    (hext : ∀ x st, S x = .ok () st → ∀ y, S (x ++ y) = .ok () st)
    (hset : ∀ x y e s, S x = .error e s → e ≠ .truncated → ∀ s', S (x ++ y) ≠ .ok () s')
    (hpx : ∀ x y, ∃ v, (Result.state (S (x ++ y))).out = (Result.state (S x)).out ++ v) :
    ∀ (ps : List (ByteArray × Nat)) {fb : Nat} {P Y : ByteArray} {rs : List Ret} {z : IS} {mem : Mem},
      FeedOut fmt S I nx fb P Y ps (rs, z) mem → S (P ++ joined ps) = .ok () st →
      TrOk fmt (P ++ joined ps) st → (∀ q ∈ ps, st.out.size ≤ q.2) → ∀ r ∈ rs, ∃ o, r = .Ok o
  | [], _, _, _, _, _, _, ⟨hrs, _⟩, _, _, _ => by subst hrs; simp
  | (p, m) :: ps, fb, P, Y, rs, z, mem, ⟨r, rs', hrs, hr⟩, hwhole, htr, hbound => by
    subst hrs
    intro r' hr'
    match r, hr with
    | .Ok o, ⟨_, _, .inl ⟨_, hfo⟩⟩ =>
      rcases List.mem_cons.mp hr' with rfl | hr'
      · exact ⟨o, rfl⟩
      · rw [joined, ← ByteArray.append_assoc] at hwhole htr
        exact FeedOut.no_err hext hset hpx ps hfo hwhole htr (fun q hq => hbound q (List.mem_cons_of_mem _ hq)) r' hr'
    | .Ok o, ⟨_, _, .inr ⟨hnil, _⟩⟩ =>
      subst hnil
      rcases List.mem_cons.mp hr' with rfl | hr'
      · exact ⟨o, rfl⟩
      · cases hr'
    | .Err e, ⟨_, _, j, hj, hE⟩ =>
      exfalso
      have hm := hbound _ List.mem_cons_self
      have hj' : P ++ p.extract 0 j ++ (p.extract j p.size ++ joined ps) = P ++ joined ((p, m) :: ps) := by
        rw [joined, ByteArray.append_assoc, ← ByteArray.append_assoc (a := p.extract 0 j), extract_split _ hj]
      rw [← hj'] at hwhole htr
      generalize P ++ p.extract 0 j = D at hwhole htr hE
      generalize p.extract j p.size ++ joined ps = rest at hwhole htr
      rcases hE with ⟨hne, hE⟩ | ⟨pos, y, hR, _, hM⟩
      · cases hR : S D with
        | ok _ st' =>
          rw [hR] at hE
          have := hext D _ hR rest
          rw [hwhole] at this
          cases this
          simp only [ErrOk] at hE
          dsimp only at hm
          omega
        | error err st' =>
          rw [hR] at hE
          by_cases ht : err = .truncated
          · rcases hE ht with h | ⟨h, -⟩
            · exact hne h
            · obtain ⟨v, hv⟩ := hpx D rest
              rw [hwhole, hR] at hv
              have := congrArg ByteArray.size hv
              simp only [Result.state, ByteArray.size_append] at this
              dsimp only at hm
              omega
          · exact hset D rest err st' hR ht st hwhole
      · have := hext D _ hR rest
        rw [hwhole] at this
        cases this
        obtain ⟨hnr, hq, hc⟩ := hM
        rcases htr with h | ⟨-, htr⟩
        · exact hnr h
        rw [trRes_append _ _ _ hq, ByteArray.size_append, UInt32.ofNat_add] at htr
        rw [htr] at hc
        cases hc

/-- Where the stream over all the pieces is whole, as `W` says, `feedAll` with
no call failing ends it, given a stream `I` holds of is not whole and input
after a whole stream leaves it whole. -/
theorem FeedOut.ended {fmt : «core:deflate/Format»} {S : Run} {I : Nat → ByteArray → ByteArray → IS → Mem → Prop}
    {nx : Nat → ByteArray → ByteArray → Nat → Nat} {W : ByteArray → Prop} (hW : ∀ x y, W x → W (x ++ y))
    (hshort : ∀ {fb P Y z mem}, I fb P Y z mem → ¬ W P) :
    ∀ (ps : List (ByteArray × Nat)) {fb : Nat} {P Y : ByteArray} {rs : List Ret} {z : IS} {mem : Mem},
      FeedOut fmt S I nx fb P Y ps (rs, z) mem → W (P ++ joined ps) → (∀ r ∈ rs, ∃ o, r = .Ok o) → z.part = .End
  | [], _, P, _, _, _, _, ⟨_, hF⟩, hwhole, _ => absurd (by rwa [joined, ByteArray.append_empty] at hwhole) (hshort hF)
  | (p, m) :: ps, fb, P, Y, rs, z, mem, ⟨r, rs', hrs, hr⟩, hwhole, hok => by
    subst hrs
    match r, hr with
    | .Ok o, ⟨_, _, .inl ⟨_, hfo⟩⟩ =>
      refine FeedOut.ended hW hshort ps hfo ?_ fun r hr => hok r (List.mem_cons_of_mem _ hr)
      rw [ByteArray.append_assoc]; exact hwhole
    | .Ok o, ⟨_, _, .inr ⟨_, _, _, _, _, _, hD⟩⟩ => exact hD.1
    | .Err e, _ => obtain ⟨o, ho⟩ := hok _ List.mem_cons_self; cases ho

/-- Where `S` ends on all the pieces with the trailer past it checking, and
each call's `max` allows all it writes, `feedAll` from a stream fed nothing has
no call fail and ends the stream, given `S` settles as `no_err` needs and a
stream `I` holds of holds only part of a trailer past where `S` ends. -/
theorem FeedOut.whole {fmt : «core:deflate/Format»} {S : Run} {I : Nat → ByteArray → ByteArray → IS → Mem → Prop}
    {nx : Nat → ByteArray → ByteArray → Nat → Nat} {st : Zlib.State}
    (hext : ∀ x st, S x = .ok () st → ∀ y, S (x ++ y) = .ok () st)
    (hset : ∀ x y e s, S x = .error e s → e ≠ .truncated → ∀ s', S (x ++ y) ≠ .ok () s')
    (hpx : ∀ x y, ∃ v, (Result.state (S (x ++ y))).out = (Result.state (S x)).out ++ v)
    (hshort : ∀ {fb P Y z mem st}, I fb P Y z mem → S P = .ok () st →
      fmt ≠ .Raw ∧ P.size < (st.pos + 7) / 8 + trLen fmt)
    {ps : List (ByteArray × Nat)} {fb : Nat} {rs : List Ret} {z : IS} {mem : Mem}
    (hfo : FeedOut fmt S I nx fb .empty .empty ps (rs, z) mem) (hrun : S (joined ps) = .ok () st)
    (htr : TrOk fmt (joined ps) st) (hbound : ∀ q ∈ ps, st.out.size ≤ q.2) :
    z.part = .End ∧ ∀ r ∈ rs, ∃ o, r = .Ok o := by
  rw [← ByteArray.empty_append (b := joined ps)] at hrun htr
  have hok := FeedOut.no_err hext hset hpx ps hfo hrun htr hbound
  refine ⟨FeedOut.ended (W := fun x => ∃ st, S x = .ok () st ∧ TrOk fmt x st)
    (fun x y ⟨st, h, htr⟩ => ⟨st, hext x st h y, htr.append y⟩) (fun hz ⟨_, h, htr⟩ => ?_) ps hfo
    ⟨st, hrun, htr⟩ hok, hok⟩
  rcases htr with h' | ⟨hq, -⟩
  · exact (hshort hz h).1 h'
  · have := (hshort hz h).2
    omega

/-! ## A raw stream -/

/-- `InflateStream::update`, fed a raw stream's input in pieces from a stream
`InflateStream::new` opens, decodes as the spec does from all the input, however
it is split: each call returns what the spec writes past what the calls before
it returned, and where the calls end the stream, with none failing, all they
returned is what `inflateAt` writes from all the pieces. Where the spec ends
the stream within all the pieces and each call's `max_output` allows all it
writes, no call fails and the calls end the stream. `Fits` counts eight
bytes of heap for each byte a call may write, the fewer of what its
`max_output` allows and what the spec writes from all the input so far, so it
admits any `max_output`, `update`'s default of `i32::MAX` among them. -/
theorem update_split (wb : Nat) (h8 : 8 ≤ wb) (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat} {fr : Nat}
    (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hFo : 2 ^ 31 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) {E : List (Nat × Nat)} (hall : ∀ x ∈ mem.blocks, x ∈ E)
    (ps : List (ByteArray × Nat))
    (hfits : Fits (Room (2 ^ wb) F fun x => inflateRun x 0 (2 ^ wb)) (nextFb (2 ^ wb) fun x => inflateRun x 0 (2 ^ wb))
      (fr + wide 5800) .empty ps) :
    ∃ Q z mem1 rs z' mem2, «core:deflate/core:deflate/InflateStream::new» .Raw (Int32.ofNat wb) mem F =
        .ok (z, mem1) ∧ feedAll z ps mem1 F = .ok ((rs, z'), mem2) ∧
      FeedOut .Raw (fun x => inflateRun x 0 (2 ^ wb)) (Fed .Raw (fun x => inflateRun x 0 (2 ^ wb)) (2 ^ wb) E Q)
        (nextFb (2 ^ wb) fun x => inflateRun x 0 (2 ^ wb)) (fr + wide 5800) .empty .empty ps (rs, z') mem2 ∧
      (z'.part = .End → (∀ r ∈ rs, ∃ o, r = .Ok o) →
        ∃ n, inflateAt (joined ps) 0 (2 ^ wb) = .ok (returned rs, n)) ∧
      (∀ st, inflateRun (joined ps) 0 (2 ^ wb) = .ok () st → (∀ q ∈ ps, st.out.size ≤ q.2) →
        z'.part = .End ∧ ∀ r ∈ rs, ∃ o, r = .Ok o) := by
  obtain ⟨mem1, Q, e, hFed⟩ := new_fed wb h8 h15 mem F h hF (by omega) hroom hall
  have hw15 : 2 ^ wb ≤ 2 ^ 15 := Nat.pow_le_pow_right (by decide) h15
  have hpx : ∀ x y, ∃ v, (Result.state (inflateRun (x ++ y) 0 (2 ^ wb))).out =
      (Result.state (inflateRun x 0 (2 ^ wb))).out ++ v := fun x y => Zlib.Prefix.inflateRun_prefix x y 0 _
  obtain ⟨⟨rs, z'⟩, mem2, e', hfo⟩ := feedAll_ok
    (fun {fb P Y z mem p m} hz ⟨hn0, hT, hm, hr, hFd⟩ => by
      have hsz : p.size ≤ (P ++ p).size := by simp only [ByteArray.size_append]; omega
      obtain ⟨res, mem', e, hfo⟩ := Fed.update (a0 := 0) hpx hz hw15 p.data
        (fun j hj => by rw [Nat.zero_add]; simp [getElem!_pos, hj]; rfl) (by omega) (by simp) hn0 hT hm
        hr hFd hFo (by omega)
      rw [Nat.zero_add] at e
      exact ⟨res, mem', e, hfo⟩)
    (fun hz => hz.going) ps hFed hfits
  refine ⟨Q, _, mem1, rs, z', mem2, e, e', hfo, fun hend hok => ?_, fun st hrun hbound => ?_⟩
  rotate_left
  · exact FeedOut.whole (fun x st h y => Zlib.Extend.inflateRun_append x y 0 _ st h)
      (fun x y e s h ht s' h' => by
        have hf : e ≠ .outOfFuel := fun hf => (Zlib.Fuel.inflateAt_fuel x 0 (2 ^ wb)).1 (by simp [inflateAt, h, hf])
        rw [Zlib.Extend.inflateRun_extends x y 0 _ (by rw [h]; exact ⟨ht, hf⟩), h] at h'
        cases h') hpx (fun hz h => hz.short h) hfo hrun (.inl rfl) hbound
  obtain ⟨st, hrun, hst, -⟩ := FeedOut.ends (fun x st h y => Zlib.Extend.inflateRun_append x y 0 _ st h)
    (fun hz => hz.going) ps hfo hend hok
  rw [ByteArray.empty_append] at hrun
  rw [ByteArray.empty_append] at hst
  exact ⟨st.pos, by simp only [inflateAt, hrun, hst]⟩

end TranslatedInflateFeed
