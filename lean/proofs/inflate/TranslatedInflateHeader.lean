import TranslatedInflateUpdate

/-!
# A zlib header read in a call of `InflateStream::update`

A zlib stream `PausedH` holds less than its header's two bytes. A call's first
pass reads them from what the stream kept and the call's first piece, which
holds both whenever the two together do, since a piece from byte 0 is at least
1024 bytes or the whole input. The rest of the call goes as for a stream past
its header, under the window the header sets.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateOutput TranslatedInflatePiece TranslatedInflateFast
  TranslatedInflateStream TranslatedInflateResume TranslatedInflateUpdate

namespace TranslatedInflateHeader

/-- The bytes of `data` and a prefix of `input` are those of `data ++ input`. -/
theorem get_prefix (data input : ByteArray) (j i : Nat) (hi : i < (data ++ input.extract 0 j).size) :
    (data ++ input.extract 0 j)[i]! = (data ++ input)[i]! := by
  have h1 : i < data.size + (input.extract 0 j).size := by rw [← ByteArray.size_append]; exact hi
  have h2 : i < data.size + input.size := by simp at h1; omega
  rw [TranslatedInflateStored.append_get! _ _ _ h1, TranslatedInflateStored.append_get! _ _ _ h2]
  split
  · rfl
  · rw [extract_get! _ _ _ _ (by omega), Nat.zero_add]

theorem hdrWin_prefix (data input : ByteArray) (j W : Nat) (h : 0 < (data ++ input.extract 0 j).size) :
    hdrWin (data ++ input.extract 0 j) W = hdrWin (data ++ input) W := by
  unfold hdrWin
  rw [get_prefix _ _ _ _ h]

theorem hdrOk_prefix (data input : ByteArray) (j : Nat) (h : 2 ≤ (data ++ input.extract 0 j).size) :
    HdrOk (data ++ input.extract 0 j)[0]!.toNat (data ++ input.extract 0 j)[1]!.toNat ↔
      HdrOk (data ++ input)[0]!.toNat (data ++ input)[1]!.toNat := by
  rw [get_prefix _ _ _ _ (by omega), get_prefix _ _ _ _ (by omega)]

/-- A stream paused before its header, its output allowed to grow to `M`. -/
theorem PausedH.allow {data : ByteArray} {Q : Nat} {o : Output} {base W : Nat} {E : List (Nat × Nat)} {z : IS}
    {mem : Mem} (h : PausedH data Q o base W E z mem) (M : Int32) :
    PausedH data Q { o with max := M } base W E { z with output := { z.output with max := M } } mem := by
  obtain ⟨bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15⟩ := h
  exact ⟨bytes, h1, h2, h3, h4, h5, h6, by rw [h7]; rfl, h8, h9, h10, h11, h12, h13, h14, h15⟩

/-- A stream paused before its header with the frontier past `base` is paused
with it past any higher bound. -/
theorem PausedH.base_le {data : ByteArray} {Q : Nat} {o : Output} {base base' W : Nat} {E : List (Nat × Nat)}
    {z : IS} {mem : Mem} (h : PausedH data Q o base W E z mem) (hb : base ≤ base') :
    PausedH data Q o base' W E z mem := by
  obtain ⟨bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15⟩ := h
  exact ⟨bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14,
    TranslatedInflateWindow.OutG.base_le h15 hb⟩

/-- How `update`'s loop leaves a zlib stream `PausedH` on `data`, given
`input`: paused again, the two short of the header's two bytes; failed on a
header the spec does not read; or past one it reads, as `LoopOut` says under
the window `hdrWin` sets. -/
def LoopOutH (data input : ByteArray) (Q : Nat) (o : Output) (base mx W : Nat) (E : List (Nat × Nat)) :
    Nat × (IS × Int32 × Ret) → Mem → Prop
  | (ex, (z', k', ret')), mem =>
    ((data ++ input).size < 2 ∧ ex = 0 ∧ k' = Int32.ofNat input.size ∧ ret' = default ∧
      PausedH (data ++ input) Q o (base + wide (data ++ input).size) W E z' mem) ∨
    (2 ≤ (data ++ input).size ∧ ¬ HdrOk (data ++ input)[0]!.toNat (data ++ input)[1]!.toNat ∧ ex = 1 ∧
      (∃ e, ret' = .Err e ∧ e ≠ .TruncatedDeflateData) ∧ z'.failed = true) ∨
    (2 ≤ (data ++ input).size ∧ HdrOk (data ++ input)[0]!.toNat (data ++ input)[1]!.toNat ∧
      LoopOut .Zlib data input Q (withWin o (Int32.ofNat (hdrWin (data ++ input) W))) base (wide (data ++ input).size)
        0 mx (hdrWin (data ++ input) W) .empty E
        (fun more => Zlib.Resume.rest ⟨data ++ more, hdrWin (data ++ input) W⟩ ⟨16, .empty⟩) .empty 0 .empty default
        (ex, (z', k', ret')) mem)

theorem room_first {b q v m : Nat} (h : b + q + 8 * (m + 273) + 1024 < 2 ^ 32) (hv : v ≤ q) :
    b + 8 * 273 + 1024 + v < 2 ^ 32 ∧ b + v + 8 * (m + 273) + 1024 < 2 ^ 32 := by
  omega

/-- `update`'s loop on a nonempty `input`, from a zlib stream paused before
its header, leaves as `LoopOutH` says. -/
theorem loop_header {data input : ByteArray} {Q : Nat} {o : Output} {base mx L W F : Nat}
    {E : List (Nat × Nat)} {z : IS} (r : Array UInt8) (a0 : Nat)
    (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!) (hb0 : a0 + input.size < 2 ^ 30)
    (hr : a0 + input.size ≤ r.size) (hn0 : 0 < input.size) (hT : (data ++ input).size < 2 ^ 30)
    (oq : Outq o .empty 0 mx W)
    (hrest : (Zlib.Result.state (Zlib.Resume.rest ⟨data ++ input, hdrWin (data ++ input) W⟩ ⟨16, .empty⟩)).out.size ≤
      L)
    (hroom : base + input.size * wide (data ++ input).size + 8 * (min mx L + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ input).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) :
    Reaches F (Wado.loop (z, 0, default)
        («core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»
          { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) }))
      (PausedH data Q o base W E z) (LoopOutH data input Q o base mx W E) := by
  have hsz : (data ++ input).size = data.size + input.size := ByteArray.size_append
  have hL : 0 < pieceLen 0 input.size ∧ 0 + pieceLen 0 input.size ≤ input.size := by unfold pieceLen; omega
  have hps : (input.extract 0 (0 + pieceLen 0 input.size)).size = pieceLen 0 input.size := by simp; omega
  have hsz1 : (data ++ input.extract 0 (0 + pieceLen 0 input.size)).size = data.size + pieceLen 0 input.size := by
    rw [ByteArray.size_append, hps]
  have hjoin : data ++ input.extract 0 (0 + pieceLen 0 input.size) ++
      input.extract (0 + pieceLen 0 input.size) input.size = data ++ input := by
    rw [ByteArray.append_assoc, extract_join input hL.2, ByteArray.extract_zero_size]
  have hw1 := hdrWin_prefix data input (0 + pieceLen 0 input.size) W (by omega)
  have hsz2 : (data ++ input.extract 0 (0 + pieceLen 0 input.size)).size ≤ (data ++ input).size := by omega
  have hWw : wide (data ++ input.extract 0 (0 + pieceLen 0 input.size)).size ≤ wide (data ++ input).size :=
    wide_mono hsz2
  have hnW : wide (data ++ input).size ≤ input.size * wide (data ++ input).size := Nat.le_mul_of_pos_left _ hn0
  have hpW : wide (data ++ input).size ≤ (0 + pieceLen 0 input.size) * wide (data ++ input).size :=
    Nat.le_mul_of_pos_left _ (by omega)
  have h00 : input.extract 0 0 = .empty := ByteArray.extract_eq_empty_iff.mpr (by omega)
  rw [show (0 : Int32) = Int32.ofNat 0 from rfl]
  refine reaches_loop (loopN_step' (S' := fun st mem => 2 ≤ (data ++ input).size ∧
      HdrOk (data ++ input)[0]!.toNat (data ++ input)[1]!.toNat ∧ ∃ k', 0 < k' ∧ k' < input.size ∧
        st.2.1 = Int32.ofNat k' ∧ st.2.2 = default ∧
        Mid .Zlib data input k' Q (withWin o (Int32.ofNat (hdrWin (data ++ input) W))) base (wide (data ++ input).size)
          0 mx (hdrWin (data ++ input) W) .empty E
          (fun more => Zlib.Resume.rest ⟨data ++ more, hdrWin (data ++ input) W⟩ ⟨16, .empty⟩) .empty 0 .empty st.1 mem)
    (by omega) (fun mem hP => ?_) (fun st => ?_))
  · obtain ⟨hroom1, hmem1⟩ := room_first hroom (Nat.le_trans hWw hnW)
    have hFd1 : 2 * ((data ++ input.extract 0 (0 + pieceLen 0 input.size)).size * 8 + 2 ^ 16) < F :=
      Nat.lt_of_le_of_lt (Nat.mul_le_mul_left 2 (Nat.add_le_add_right (Nat.mul_le_mul_right 8 hsz2) _)) hFd
    have hcap : CapOk (Zlib.Resume.rest ⟨data ++ input.extract 0 (0 + pieceLen 0 input.size),
        hdrWin (data ++ input.extract 0 (0 + pieceLen 0 input.size)) W⟩ ⟨16, .empty⟩) 0 L := by
      rw [hw1]
      obtain ⟨x, hx⟩ := Zlib.Prefix.rest_pre (data ++ input.extract 0 (0 + pieceLen 0 input.size))
        (input.extract (0 + pieceLen 0 input.size) input.size) (hdrWin (data ++ input) W) ⟨16, .empty⟩
      rw [hjoin] at hx
      have := congrArg ByteArray.size hx
      rw [ByteArray.size_append] at this
      unfold CapOk; omega
    obtain ⟨⟨ri, z'⟩, mem', e, hpo⟩ := decode_piece_header (data := data)
      (piece := input.extract 0 (0 + pieceLen 0 input.size)) (Lc := L) r a0 (a0 + input.size) 0
      (fun j hj => by
        rw [hps] at hj
        rw [Nat.add_zero, hd j (by omega), extract_get! _ _ _ _ (by rw [hps]; exact hj), Nat.zero_add])
      (by omega) (by omega) (by rw [hps]; omega) hr (by rw [hps]; exact hL.1) (by omega) oq hroom1 hmem1
      hFd1 hFo hcap mem hP
    rw [hps] at e
    rcases hpo with ⟨hsh, hri, hPa⟩ | ⟨h2, hbad, ⟨er, hri, hne⟩, hf, -⟩ | ⟨h2, hh, hpo⟩
    · subst hri
      refine ⟨_, mem', pass_eq r a0 0 hb0 hn0 e, ?_⟩
      have hp1 : 0 + pieceLen 0 input.size = input.size := by
        have : pieceLen 0 input.size = min (max 0 1024) (input.size - 0) := rfl
        omega
      have hpart : z'.part = .Header := by obtain ⟨_, _, _, _, h, -⟩ := hPa; exact h
      simp only [passRes]
      rw [hpart, hps, i32_add, i32_beq _ _ (by omega) (by omega), decide_eq_true hp1]
      simp only [Bool.false_or, ↓reduceIte]
      rw [hp1, ByteArray.extract_zero_size] at hPa
      exact .inl ⟨by omega, rfl, by rw [hp1], rfl, hPa⟩
    · subst hri
      refine ⟨_, mem', pass_eq r a0 0 hb0 hn0 e, ?_⟩
      exact .inr (.inl ⟨by omega, fun h => hbad ((hdrOk_prefix _ _ _ h2).mpr h), rfl, ⟨er, rfl, hne⟩, hf⟩)
    · rw [hw1] at hpo
      have hh' := (hdrOk_prefix _ _ _ h2).mp hh
      obtain ⟨res, e', hpo'⟩ := pass_of_piece (ret := default) r a0 0 hb0 hn0 e hpo
      refine ⟨res, mem', e', ?_⟩
      have hs := pass_step (data := data) (y := .empty) (X := .empty) (t := 0) (out := .empty) (base := base)
        (W := wide (data ++ input).size)
        (run0 := fun more => Zlib.Resume.rest ⟨data ++ more, hdrWin (data ++ input) W⟩ ⟨16, .empty⟩) hn0
        (Nat.add_le_add_left (Nat.le_trans hWw hpW) base) (by
          rw [h00]
          simp only [ByteArray.append_empty, ByteArray.empty_append, ByteArray.size_empty,
            show (0 : UInt32) + UInt32.ofNat 0 = 0 from rfl]
          exact hpo')
      cases res with
      | next st' =>
        obtain ⟨k', hk0, hlt, hk', hr', hM⟩ := hs
        exact ⟨by omega, hh', k', hk0, hlt, hk', hr', hM⟩
      | done ex st' => exact .inr (.inr ⟨by omega, hh', hs⟩)
  · obtain ⟨z', k', ret'⟩ := st
    rintro mem ⟨h2, hh, k', hk0, hk, hkk, hret, hM⟩
    dsimp only at hkk hret
    subst hkk hret
    obtain ⟨res, mem', e, hlo⟩ := loopN_ok (.inr rfl) r a0 k' (F - 1) hd hb0 hr hk hT (Nat.le_refl 0)
      (oq.withWin (Nat.min_le_right _ _)) hrest (by rw [Nat.zero_add]; exact hroom) hFd hFo (by omega) mem hM
    exact ⟨res, mem', e, .inr (.inr ⟨h2, hh, hlo⟩)⟩

/-- How a call of `update` on `input` leaves a zlib stream `PausedH` on
`data`, its output bounded by `mx` from `o`: paused again, nothing returned,
the two short of the header's two bytes; failed on a header the spec does not
read; or past one it reads, as `CallOut` says under the window `hdrWin`
sets. -/
def CallOutH (data input : ByteArray) (Q : Nat) (o : Output) (base mx L W : Nat) (E : List (Nat × Nat)) :
    Ret × IS → Mem → Prop
  | (res, z'), mem =>
    ((data ++ input).size < 2 ∧ res = .Ok { output := listOf .empty, consumed := Int32.ofNat input.size } ∧
      PausedH (data ++ input) Q o
        (base + input.size * wide (data ++ input).size + 8 * (min mx L + 273) + 1024 + wide (3 * W + 273)) W E z'
        mem) ∨
    (2 ≤ (data ++ input).size ∧ ¬ HdrOk (data ++ input)[0]!.toNat (data ++ input)[1]!.toNat ∧
      (∃ e, res = .Err e ∧ e ≠ .TruncatedDeflateData) ∧ z'.failed = true) ∨
    (2 ≤ (data ++ input).size ∧ HdrOk (data ++ input)[0]!.toNat (data ++ input)[1]!.toNat ∧
      CallOut .Zlib data input Q (withWin o (Int32.ofNat (hdrWin (data ++ input) W))) base mx L
        (hdrWin (data ++ input) W) E
        (fun more => Zlib.Resume.rest ⟨data ++ more, hdrWin (data ++ input) W⟩ ⟨16, .empty⟩) .empty 0 .empty (res, z')
        mem)

theorem room_keep {b q v m c : Nat} (h : b + q + 8 * (m + 273) + 1024 + c < 2 ^ 32) (hv : v ≤ q) :
    b + v + 8 * (ByteArray.empty.size + 273) + 1024 + c < 2 ^ 32 ∧
      b + v + 8 * (ByteArray.empty.size + 273) + 1024 + c ≤ b + q + 8 * (m + 273) + 1024 + c := by
  simp only [ByteArray.size_empty]
  omega

/-- One call of `update` on a nonempty `input`, from a zlib stream paused
before its header, lets the output grow by `more` and leaves as `CallOutH`
says. -/
theorem update_header_ok {data input : ByteArray} {Q : Nat} {o : Output} {base mx L W more F : Nat}
    {E : List (Nat × Nat)} {z : IS} {mem : Mem} (r : Array UInt8) (a0 : Nat)
    (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!) (hb0 : a0 + input.size < 2 ^ 30)
    (hr : a0 + input.size ≤ r.size) (hn0 : 0 < input.size) (hT : (data ++ input).size < 2 ^ 30)
    (hP : PausedH data Q o base W E z mem) (oq : Outq o .empty 0 mx W) (hmore : more < 2 ^ 31)
    (hrest : (Zlib.Result.state (Zlib.Resume.rest ⟨data ++ input, hdrWin (data ++ input) W⟩ ⟨16, .empty⟩)).out.size ≤
      L)
    (hroom : base + input.size * wide (data ++ input).size + 8 * (min (allowed 0 more) L + 273) + 1024 +
      wide (3 * W + 273) < 2 ^ 32)
    (hFd : 2 * ((data ++ input).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) :
    ∃ res mem', «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (Int32.ofNat more) mem F =
        .ok (res, mem') ∧
      CallOutH data input Q { o with max := Int32.ofNat (allowed 0 more) } base (allowed 0 more) L W E res mem' := by
  have hW : W ≤ 32768 := by obtain ⟨_, _, _, _, _, _, h, -⟩ := hP; exact h
  have hl : z.output.len = Int32.ofNat 0 := by obtain ⟨_, _, _, _, _, _, _, h, -⟩ := hP; rw [h]; rfl
  have h30F : 2 ^ 30 < F := Nat.lt_trans (by decide) hFo
  have hw' : hdrWin (data ++ input) W ≤ W := Nat.min_le_right _ _
  have oq' := Outq.allow oq 0 more (by have := oq.hmx; omega)
  obtain ⟨⟨ex, z', k', ret'⟩, mem', e, hlo⟩ := loop_header (L := L) r a0 hd hb0 hr hn0 hT oq' hrest
    (Nat.lt_of_le_of_lt (Nat.le_add_right _ _) hroom) hFd hFo mem (PausedH.allow hP _)
  rcases hlo with ⟨hsh, rfl, rfl, rfl, hPa⟩ | ⟨h2, hbad, rfl, ⟨er, rfl, hne⟩, hf⟩ | ⟨h2, hh, hL⟩
  · rw [update_eq r a0 hl (by have := oq.hmx; omega) hmore e]
    simp only [show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte]
    obtain ⟨bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, hO⟩ := hPa
    have hO' : OutG (base + wide (data ++ input).size) 0 .empty [(Q, 5800)] E (fun _ => True) bytes
        (ByteArray.empty ++ ByteArray.empty) mem' := by rwa [ByteArray.append_empty]
    have hlist := to_list_of_out (o := { o with max := Int32.ofNat (allowed 0 more) }) hO' (by decide) hFo
    rw [show (ByteArray.empty ++ ByteArray.empty).size = 0 by simp, show ByteArray.empty.size = 0 by simp] at hlist
    obtain ⟨hk1, hk2⟩ := room_keep hroom (Nat.le_mul_of_pos_left (wide (data ++ input).size) hn0)
    obtain ⟨bytes', mem'', ek, hO2, -⟩ := TranslatedInflateWindow.keep_window_ok oq' (Nat.le_trans hW (by decide))
      (fun _ _ _ _ _ => trivial) hO hk1 h30F
    have hk0 : TranslatedInflateWindow.keptOf W ByteArray.empty.size = 0 :=
      Nat.le_zero.mp (TranslatedInflateWindow.keptOf_le W 0).1
    rw [hk0, ByteArray.extract_eq_empty_iff.mpr (by simp)] at hO2
    rw [hk0] at ek
    rw [h7, bind_ok _ _ _ _ _ _ hlist]
    rw [show (outWith { o with max := Int32.ofNat (allowed 0 more) } bytes 0) =
      outWith { o with max := Int32.ofNat (allowed 0 more) } bytes ByteArray.empty.size from rfl,
      bind_ok _ _ _ _ _ _ ek]
    refine ⟨_, _, rfl, .inl ⟨hsh, rfl, bytes', h1, h2, h3, h4, h5, h6, rfl, h8, h9, h10, h11, h12, h13, h14,
      TranslatedInflateWindow.OutG.base_le hO2 hk2⟩⟩
  · rw [update_eq r a0 hl (by have := oq.hmx; omega) hmore e]
    exact ⟨_, _, rfl, .inr (.inl ⟨h2, hbad, ⟨er, rfl, hne⟩, hf⟩)⟩
  · obtain ⟨res, mem'', e', hc⟩ := update_of_loop (o := withWin o (Int32.ofNat (hdrWin (data ++ input) W)))
      (out := .empty) (L := L) (more := more)
      (run0 := fun more => Zlib.Resume.rest ⟨data ++ more, hdrWin (data ++ input) W⟩ ⟨16, .empty⟩) r a0 hl
      (Nat.zero_le _) (oq.withWin hw') (by omega) hmore hrest
      (fun x y => by
        obtain ⟨v, hv⟩ := Zlib.Prefix.rest_pre (data ++ x) y (hdrWin (data ++ input) W) ⟨16, .empty⟩
        rw [ByteArray.append_assoc] at hv
        exact ⟨v, hv⟩)
      (Nat.lt_of_le_of_lt (Nat.add_le_add_left (wide_mono (by omega)) _) hroom) hFo ⟨_, _, e, hL⟩
    exact ⟨res, mem'', e', .inr (.inr ⟨h2, hh, hc⟩)⟩

end TranslatedInflateHeader
