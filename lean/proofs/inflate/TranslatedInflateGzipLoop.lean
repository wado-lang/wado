import TranslatedInflateGzipPiece
import TranslatedInflateFeed

/-!
# A gzip header read across the passes of `InflateStream::update`'s loop

A gzip member `PausedG` holds less than its header. Unlike a zlib header, a
gzip header has no bound on its length, so the loop may pass over several
pieces before it reaches the blocks. Each pass reads on as the scan of all the
input so far goes on (`decode_piece_gzip`), and once a pass reaches the blocks
the rest of the loop goes as for a member past its header (`loopN_ok`).
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateReserve TranslatedInflateGrow TranslatedInflateFast TranslatedInflateOutput
  TranslatedInflateStream TranslatedInflateResume TranslatedInflateGzip TranslatedInflatePiece TranslatedInflateUpdate
  TranslatedInflateGzipScan TranslatedInflateGzipParts TranslatedInflateGzipPiece

namespace TranslatedInflateGzipLoop

/-- A pass that leaves a stream in its header goes on unless it used up the
input. -/
theorem passRes_head {n k : Nat} {ret : Ret} {m : Int32} {z' : IS} (g : GP) (hpart : z'.part = toPart g) :
    passRes n k ret (.Ok m, z') =
      if Int32.ofNat k + m == Int32.ofNat n then .done 0 (z', Int32.ofNat k + m, ret)
      else .next (z', Int32.ofNat k + m, ret) := by
  cases g <;> simp [passRes, hpart, toPart]

/-- The run of the body of a gzip member whose blocks start at byte `p` of
`data` and what follows it. -/
def bodyRun (w : Nat) (data : ByteArray) (p : Nat) : Run :=
  fun more => Zlib.Resume.rest ⟨data ++ more, w⟩ ⟨p * 8, .empty⟩

/-- A gzip member still in its header once `update`'s loop has consumed `k`
bytes of `input`: `PausedG` on `data` and those bytes, the frontier past
`base` by at most a block of the whole input for each byte. -/
def MidG (data input : ByteArray) (k Q : Nat) (o : Output) (base W : Nat) (E : List (Nat × Nat)) (z : IS)
    (mem : Mem) : Prop :=
  ∃ g q b, b ≤ base + k * W ∧ PausedG (data ++ input.extract 0 k) g q Q o b E z mem

/-- How `update`'s loop leaves a gzip member `MidG` on `data`, given `input`,
by where the scan of the two stops: all of `input` consumed and the member
still in its header; failed where the scan fails; or past the header, as
`LoopOut` says of the member's body. -/
def LoopOutG (data input : ByteArray) (Q : Nat) (o : Output) (base W mx w : Nat) (E : List (Nat × Nat)) :
    Nat × (IS × Int32 × Ret) → Mem → Prop
  | (ex, (z', k', ret')), mem =>
    (ex = 0 ∧ k' = Int32.ofNat input.size ∧ ret' = default ∧ MidG data input input.size Q o base W E z' mem) ∨
    (gloop (data ++ input) .head 0 = .fail ∧ ex = 1 ∧ (∃ e, ret' = .Err e ∧ e ≠ .TruncatedDeflateData) ∧
      z'.failed = true) ∨
    (∃ p, gloop (data ++ input) .head 0 = .body p ∧
      LoopOut .Gzip data input Q o base W 0 mx w .empty E (bodyRun w data p) .empty 0 .empty default
        (ex, (z', k', ret')) mem)

/-- Where the scan of a prefix of the input does not pause, the scan of all of
it stops where that one does. -/
theorem gloop_prefix {x : ByteArray} (y : ByteArray) (h : ∀ g q, gloop x .head 0 ≠ .pause g q) :
    gloop (x ++ y) .head 0 = gloop x .head 0 :=
  (gloop_append x y .head 0 (Nat.zero_le _)).2 h

/-- `update`'s loop on `input`, from a gzip member `MidG` at `k0`, leaves as
`LoopOutG` says. -/
theorem loopN_gzip {data input : ByteArray} {Q : Nat} {o : Output} {base mx L w F : Nat} {E : List (Nat × Nat)}
    (r : Array UInt8) (a0 : Nat) (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!)
    (hb0 : a0 + input.size < 2 ^ 30) (hr : a0 + input.size ≤ r.size) (hT : (data ++ input).size < 2 ^ 30)
    (oq : Outq o .empty 0 mx w) (hrest : (Zlib.Result.state (grun w (data ++ input))).out.size ≤ L)
    (hroom : base + input.size * wide (data ++ input).size + 8 * (min mx L + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ input).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) :
    ∀ G k0 z, k0 < input.size → input.size - k0 < G →
    Reaches F (loopN
        («core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»
          { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) }) G
        (z, Int32.ofNat k0, default))
      (MidG data input k0 Q o base (wide (data ++ input).size) E z)
      (LoopOutG data input Q o base (wide (data ++ input).size) mx w E) := by
  generalize hWd : wide (data ++ input).size = W at *
  have hsz : (data ++ input).size = data.size + input.size := ByteArray.size_append
  intro G
  induction G with
  | zero => intro _ _ _ _; omega
  | succ G ih =>
  intro k0 z hk0 hG
  refine loopN_step' (S' := fun st mem => ∃ k', k0 < k' ∧ k' < input.size ∧ st.2.1 = Int32.ofNat k' ∧
      st.2.2 = default ∧ (MidG data input k' Q o base W E st.1 mem ∨
        ∃ p, gloop (data ++ input) .head 0 = .body p ∧
          Mid .Gzip data input k' Q o base W 0 mx w .empty E (bodyRun w data p) .empty 0 .empty st.1 mem))
    (by omega) (fun mem hP => ?_) (fun st => ?_)
  rotate_left
  · obtain ⟨z', kk, ret'⟩ := st
    rintro mem ⟨k', hk, hlt, hkk, hret, hM | ⟨p, hp, hM⟩⟩
    · dsimp only at hkk hret
      subst hkk hret
      exact ih k' z' hlt (by omega) mem hM
    · dsimp only at hkk hret
      subst hkk hret
      have hrest' : (Zlib.Result.state (bodyRun w data p input)).out.size ≤ L := by
        unfold grun at hrest
        rw [hp] at hrest
        exact hrest
      exact (loopN_ok r a0 k' G hd hb0 hr hlt hT (by simp) oq hrest' (by rw [Nat.zero_add, hWd]; exact hroom) hFd
        hFo (by omega)).mono (fun _ h => hWd ▸ h) (fun res _ h => .inr (.inr ⟨p, hp, hWd ▸ h⟩)) mem hM
  obtain ⟨g, q, b, hb, hPa⟩ := hP
  have hL : 0 < pieceLen k0 input.size ∧ k0 + pieceLen k0 input.size ≤ input.size := by unfold pieceLen; omega
  have hps : (input.extract k0 (k0 + pieceLen k0 input.size)).size = pieceLen k0 input.size := by simp; omega
  have hj : data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size) =
      data ++ input.extract 0 (k0 + pieceLen k0 input.size) := by
    rw [ByteArray.append_assoc, extract_join input (by omega)]
  have hwhole : data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size) ++
      input.extract (k0 + pieceLen k0 input.size) input.size = data ++ input := by
    rw [hj, ByteArray.append_assoc, extract_join input hL.2, ByteArray.extract_zero_size]
  have hD : (data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size)).size ≤
      (data ++ input).size := by
    have := congrArg ByteArray.size hwhole
    rw [ByteArray.size_append] at this
    omega
  have hsettle : (∀ g q, gloop (data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size)) .head 0
      ≠ .pause g q) → gloop (data ++ input) .head 0 =
        gloop (data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size)) .head 0 := fun h => by
    rw [← hwhole]
    exact gloop_prefix _ h
  have hv : ∀ c,
      wide ((data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size)).size - c) ≤ W :=
    fun c => hWd ▸ wide_mono (Nat.le_trans (Nat.sub_le _ _) hD)
  have hkW : b + W ≤ base + (k0 + pieceLen k0 input.size) * W := by
    have := Nat.mul_le_mul_right W (show k0 + 1 ≤ k0 + pieceLen k0 input.size by omega)
    rw [Nat.add_mul, Nat.one_mul] at this; omega
  have hnW : (k0 + pieceLen k0 input.size) * W ≤ input.size * W := Nat.mul_le_mul_right W hL.2
  have hroom' := room_le hkW hnW (hv q) hroom
  have hroom1 : b + 8 * 273 + 1024 +
      wide ((data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size)).size - q) < 2 ^ 32 :=
    Nat.lt_of_le_of_lt (by omega) hroom'
  have hmem1 : b + wide ((data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size)).size - q) +
      8 * (min mx L + 273) + 1024 < 2 ^ 32 := Nat.lt_of_le_of_lt (by omega) hroom'
  have hb' : b + wide ((data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size)).size - q) ≤
      base + (k0 + pieceLen k0 input.size) * W := by
    have := hv q
    omega
  have hFd' : 2 * ((data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size)).size * 8 + 2 ^ 16)
      < F := Nat.lt_of_le_of_lt (Nat.mul_le_mul_left 2 (Nat.add_le_add_right (Nat.mul_le_mul_right 8 hD) _)) hFd
  have hcap : ∀ p, gloop (data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size)) .head 0 =
      .body p → CapOk (Zlib.Resume.rest
        ⟨data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size), w⟩ ⟨p * 8, .empty⟩)
        0 L :=
    fun p hp => by
    have hw := hsettle (fun g q h => by rw [hp] at h; cases h)
    rw [hp] at hw
    obtain ⟨x, hx⟩ := Zlib.Prefix.rest_pre
      (data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size))
      (input.extract (k0 + pieceLen k0 input.size) input.size) w ⟨p * 8, .empty⟩
    rw [hwhole] at hx
    simp only [grun, hw] at hrest
    have := congrArg ByteArray.size hx
    rw [ByteArray.size_append] at this
    unfold CapOk; omega
  obtain ⟨⟨ri, z'⟩, mem', e, hpo⟩ := decode_piece_gzip (data := data ++ input.extract 0 k0)
    (piece := input.extract k0 (k0 + pieceLen k0 input.size)) (Lc := L) r a0 (a0 + input.size) k0
    (fun j hj => by
      have hj' := hj
      rw [hps] at hj'
      rw [Nat.add_assoc, hd (k0 + j) (by omega), extract_get! _ _ _ _ hj])
    (by omega) (by omega) (by rw [hps]; omega) hr (by rw [hps]; exact hL.1) (by omega) oq hroom1 hmem1
    hFd' hFo hcap mem hPa
  rw [hps] at e
  obtain ⟨hpause, hfail, hbody⟩ := hpo
  rcases hx : gloop (data ++ input.extract 0 k0 ++ input.extract k0 (k0 + pieceLen k0 input.size)) .head 0 with
    ⟨g', q'⟩ | p | _
  · obtain ⟨rfl, hPa'⟩ := hpause g' q' hx
    refine ⟨_, mem', pass_eq r a0 k0 hb0 hk0 e, ?_⟩
    have hpart : z'.part = toPart g' := by obtain ⟨_, _, _, _, _, _, h, -⟩ := hPa'; exact h
    rw [passRes_head g' hpart, hps, i32_add, i32_beq _ _ (by omega) (by omega)]
    rw [hj] at hPa' hb'
    by_cases hn' : k0 + pieceLen k0 input.size = input.size
    · rw [decide_eq_true hn', ite_eq_left rfl]
      rw [hn'] at hPa' hb'
      exact .inl ⟨rfl, by rw [hn'], rfl, g', q', _, hb', hPa'⟩
    · rw [decide_eq_false hn', ite_eq_right (by decide)]
      exact ⟨k0 + pieceLen k0 input.size, by omega, by omega, rfl, rfl, .inl ⟨g', q', _, hb', hPa'⟩⟩
  · have hw := hsettle (fun g q h => by rw [hx] at h; cases h)
    rw [hx] at hw
    obtain ⟨res, e', hpo'⟩ := pass_of_piece (ret := default) r a0 k0 hb0 hk0 e (hbody p hx)
    refine ⟨res, mem', e', ?_⟩
    have hrun : (fun more => Zlib.Resume.rest ⟨data ++ input.extract 0 k0 ++ more, w⟩ ⟨p * 8, .empty⟩) =
        fun more => bodyRun w data p (input.extract 0 k0 ++ more) :=
      funext fun _ => by rw [bodyRun, ByteArray.append_assoc]
    rw [hrun] at hpo'
    have hs := pass_step (data := data) (y := .empty) (X := .empty) (t := 0) (out := .empty) (base := base) (W := W)
      (run0 := bodyRun w data p) hk0 (by have := hv q; omega) (by
        simp only [ByteArray.append_empty, ByteArray.size_empty, show (0 : UInt32) + UInt32.ofNat 0 = 0 from rfl]
        exact hpo')
    cases res with
    | next st' =>
      obtain ⟨k', hk0', hlt, hk', hr', hM⟩ := hs
      exact ⟨k', hk0', hlt, hk', hr', .inr ⟨p, hw, hM⟩⟩
    | done ex st' => exact .inr (.inr ⟨p, hw, hs⟩)
  · have hw := hsettle (fun g q h => by rw [hx] at h; cases h)
    rw [hx] at hw
    obtain ⟨⟨er, rfl, hne⟩, hf, -⟩ := hfail hx
    refine ⟨_, mem', pass_eq r a0 k0 hb0 hk0 e, ?_⟩
    simp only [passRes]
    exact .inr (.inl ⟨hw, rfl, ⟨er, rfl, hne⟩, hf⟩)

/-- A member paused in its header, its output allowed to grow to `M`. -/
theorem PausedG.allow {data : ByteArray} {gp : GP} {c Q : Nat} {o : Output} {base : Nat} {E : List (Nat × Nat)}
    {z : IS} {mem : Mem} (h : PausedG data gp c Q o base E z mem) (M : Int32) :
    PausedG data gp c Q { o with max := M } base E { z with output := { z.output with max := M } } mem := by
  obtain ⟨bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17⟩ := h
  exact ⟨bytes, h1, h2, h3, h4, h5, h6, by rw [h7]; rfl, h8, h9, h10, h11, h12, h13, h14, h15, h16, h17⟩

/-- How a call of `update` on `input` leaves a gzip member `PausedG` on `data`,
its output bounded by `mx` from `o`, by where the scan of the two stops: paused
again, nothing returned; failed where the scan fails; or past the header, as
`CallOut` says of the member's body. -/
def CallOutG (data input : ByteArray) (Q : Nat) (o : Output) (base mx L w : Nat) (E : List (Nat × Nat)) :
    Ret × IS → Mem → Prop
  | (res, z'), mem =>
    (res = .Ok { output := listOf .empty, consumed := Int32.ofNat input.size } ∧
      ∃ g q, PausedG (data ++ input) g q Q o
        (base + input.size * wide (data ++ input).size + 8 * (min mx L + 273) + 1024 + wide (3 * w + 273)) E z'
        mem) ∨
    (gloop (data ++ input) .head 0 = .fail ∧ (∃ e, res = .Err e ∧ e ≠ .TruncatedDeflateData) ∧
      z'.failed = true) ∨
    (∃ p, gloop (data ++ input) .head 0 = .body p ∧
      CallOut .Gzip data input Q o base mx L w E (bodyRun w data p) .empty 0 .empty (res, z') mem)

/-- One call of `update` on a nonempty `input`, from a gzip member paused in
its header, lets the output grow by `more` and leaves as `CallOutG` says. -/
theorem update_gzip_ok {data input : ByteArray} {gp : GP} {c Q : Nat} {o : Output} {base mx L w more F : Nat}
    {E : List (Nat × Nat)} {z : IS} {mem : Mem} (r : Array UInt8) (a0 : Nat)
    (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!) (hb0 : a0 + input.size < 2 ^ 30)
    (hr : a0 + input.size ≤ r.size) (hn0 : 0 < input.size) (hT : (data ++ input).size < 2 ^ 30)
    (hP : PausedG data gp c Q o base E z mem) (oq : Outq o .empty 0 mx w) (hw : w ≤ 2 ^ 15) (hmore : more < 2 ^ 31)
    (hrest : (Zlib.Result.state (grun w (data ++ input))).out.size ≤ L)
    (hroom : base + input.size * wide (data ++ input).size + 8 * (min (allowed 0 more) L + 273) + 1024 +
      wide (3 * w + 273) < 2 ^ 32)
    (hFd : 2 * ((data ++ input).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) :
    ∃ res mem', «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (Int32.ofNat more) mem F =
        .ok (res, mem') ∧
      CallOutG data input Q { o with max := Int32.ofNat (allowed 0 more) } base (allowed 0 more) L w E res mem' := by
  have hl : z.output.len = Int32.ofNat 0 := by obtain ⟨_, _, _, _, _, _, _, h, -⟩ := hP; rw [h]; rfl
  have h30F : 2 ^ 30 < F := Nat.lt_trans (by decide) hFo
  have oq' := Outq.allow oq 0 more (by have := oq.hmx; omega)
  have hM0 : MidG data input 0 Q { o with max := Int32.ofNat (allowed 0 more) } base (wide (data ++ input).size) E
      { z with output := { z.output with max := Int32.ofNat (allowed 0 more) } } mem := by
    refine ⟨gp, c, base, by omega, ?_⟩
    rw [ByteArray.extract_eq_empty_iff.mpr (by omega), ByteArray.append_empty]
    exact PausedG.allow hP _
  obtain ⟨⟨ex, z', k', ret'⟩, mem', e, hlo⟩ := reaches_loop (loopN_gzip (L := L) r a0 hd hb0 hr hT oq' hrest
    (Nat.lt_of_le_of_lt (Nat.le_add_right _ _) hroom) hFd hFo F 0 _ hn0 (by omega)) mem hM0
  rcases hlo with ⟨rfl, rfl, rfl, g, q, b, hb, hPa⟩ | ⟨hf, rfl, ⟨er, rfl, hne⟩, hfl⟩ | ⟨p, hp, hL⟩
  · rw [update_eq r a0 hl (by have := oq.hmx; omega) hmore e]
    simp only [show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte]
    rw [ByteArray.extract_zero_size] at hPa
    obtain ⟨bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15, h16, hO⟩ := hPa
    have hO' : OutG b 0 .empty [(Q, 5800)] E (fun _ => True) bytes (ByteArray.empty ++ ByteArray.empty) mem' := by
      rwa [ByteArray.append_empty]
    have hlist := to_list_of_out (o := { o with max := Int32.ofNat (allowed 0 more) }) hO' (by decide) hFo
    rw [show (ByteArray.empty ++ ByteArray.empty).size = 0 by simp, show ByteArray.empty.size = 0 by simp] at hlist
    have hk2 := keep_le (q := wide (3 * w + 273)) hb (Nat.zero_le (min (allowed 0 more) L))
    obtain ⟨bytes', mem'', ek, hO2, -⟩ := TranslatedInflateWindow.keep_window_ok oq' hw
      (fun _ _ _ _ _ => trivial) hO (Nat.lt_of_le_of_lt hk2 hroom) h30F
    have hk0 : TranslatedInflateWindow.keptOf w ByteArray.empty.size = 0 :=
      Nat.le_zero.mp (TranslatedInflateWindow.keptOf_le w 0).1
    rw [hk0, ByteArray.extract_eq_empty_iff.mpr (by simp)] at hO2
    rw [hk0] at ek
    rw [h7, bind_ok _ _ _ _ _ _ hlist]
    rw [show (outWith { o with max := Int32.ofNat (allowed 0 more) } bytes 0) =
      outWith { o with max := Int32.ofNat (allowed 0 more) } bytes ByteArray.empty.size from rfl,
      bind_ok _ _ _ _ _ _ ek]
    refine ⟨_, _, rfl, .inl ⟨rfl, g, q, bytes', h1, h2, h3, h4, h5, h6, rfl, h8, h9, h10, h11, h12, h13, h14, h15,
      h16, TranslatedInflateWindow.OutG.base_le hO2 hk2⟩⟩
  · rw [update_eq r a0 hl (by have := oq.hmx; omega) hmore e]
    exact ⟨_, _, rfl, .inr (.inl ⟨hf, ⟨er, rfl, hne⟩, hfl⟩)⟩
  · have hrest' : (Zlib.Result.state (bodyRun w data p input)).out.size ≤ L := by
      simp only [grun, hp] at hrest
      exact hrest
    obtain ⟨res, mem'', e', hc⟩ := update_of_loop (o := o) (out := .empty) (L := L) (more := more)
      (run0 := bodyRun w data p) r a0 hl (Nat.zero_le _) oq hw hmore hrest'
      (fun x y => by
        obtain ⟨v, hv⟩ := Zlib.Prefix.rest_pre (data ++ x) y w ⟨p * 8, .empty⟩
        rw [ByteArray.append_assoc] at hv
        exact ⟨v, hv⟩)
      hroom hFo ⟨_, _, e, hL⟩
    exact ⟨res, mem'', e', .inr (.inr ⟨p, hp, hc⟩)⟩

end TranslatedInflateGzipLoop
