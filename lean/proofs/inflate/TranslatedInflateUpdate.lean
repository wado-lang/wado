import TranslatedInflateWindow

/-!
# One call of `InflateStream::update`

A call lets the output grow by what it is asked for, then decodes its input in
pieces, each a `decode_piece` on a stream `Paused` between pieces.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateOutput TranslatedInflatePiece TranslatedInflateFast

namespace TranslatedInflateUpdate

/-- The bound `Output::allow` sets: what the output holds and `more` past it,
short of where the room for a symbol would pass `i32`. -/
def allowed (n more : Nat) : Nat := n + min more (2147483647 - 273 - n)

/-- `Output::allow` raises the bound the output may grow to, and keeps the rest. -/
theorem allow_ok (o : Output) (n more : Nat) (mem : Mem) (F : Nat) (hl : o.len = Int32.ofNat n)
    (hn : n + 273 < 2 ^ 31) (hm : more < 2 ^ 31) :
    «core:deflate/core:deflate/Output::allow» o (Int32.ofNat more) mem F =
      .ok (((), { o with max := Int32.ofNat (allowed n more) }), mem) := by
  have hmin : «core:prelude/numeric.wado/i32::min» (Int32.ofNat more) (Int32.ofNat (2147483647 - 273 - n)) =
      pure (Int32.ofNat (min more (2147483647 - 273 - n))) := by
    simp (disch := omega) only [«core:prelude/numeric.wado/i32::min», i32_lt]
    by_cases h : more < 2147483647 - 273 - n
    · simp only [h, decide_true, Builtin.select, ↓reduceIte, Nat.min_eq_left (Nat.le_of_lt h)]
    · simp only [h, decide_false, Builtin.select, Bool.false_eq_true, ↓reduceIte,
        Nat.min_eq_right (Nat.le_of_not_lt h)]
  simp (disch := omega) only [«core:deflate/core:deflate/Output::allow», «core:deflate/SYMBOL_ROOM», hl, i32_lit,
    i32_sub, i32_add, pure_bind, hmin, allowed]
  rfl

/-- A stream paused within `mx` is paused within any bound it has not passed. -/
theorem Paused.allow {data : ByteArray} {c Q : Nat} {o : Output} {base s mx w : Nat} {pre : ByteArray}
    {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32} {out : ByteArray} {z : IS} {mem : Mem}
    (h : Paused data c Q o base s mx w pre E run0 X t out z mem) (M : Int32) (mx' : Nat) (hmx : s + out.size ≤ mx') :
    Paused data c Q { o with max := M } base s mx' w pre E run0 X t out
      { z with output := { z.output with max := M } } mem := by
  obtain ⟨a, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, -, h11, h12⟩ := h
  exact ⟨a, bytes, h1, h2, h3, h4, h5, h6, by rw [h7]; rfl, h8, h9, hmx, h11, h12⟩

/-- A stream paused with the frontier past `base` is paused with it past any
higher bound. -/
theorem Paused.base_le {data : ByteArray} {c Q : Nat} {o : Output} {base base' s mx w : Nat} {pre : ByteArray}
    {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32} {out : ByteArray} {z : IS} {mem : Mem}
    (h : Paused data c Q o base s mx w pre E run0 X t out z mem) (hb : base ≤ base') :
    Paused data c Q o base' s mx w pre E run0 X t out z mem := by
  obtain ⟨a, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12⟩ := h
  exact ⟨a, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, TranslatedInflateWindow.OutG.base_le h12 hb⟩

theorem wide_mono {m n : Nat} (h : m ≤ n) : wide m ≤ wide n := by
  unfold wide; omega

/-- The length of the piece the loop decodes once `k` of `n` bytes are
consumed: as many as it consumed, at least `FIRST_PIECE`, at most what is left. -/
def pieceLen (k n : Nat) : Nat := min (max k 1024) (n - k)

abbrev Ret := «core:prelude/option.wado/Result<core:deflate/Inflated,core:deflate/DeflateError>»

/-- How a pass of `update`'s loop leaves a stream `Paused` on `data` from `c`,
`k` of the `n` bytes of its input consumed, given the piece it decodes: paused
again past the piece, the next pass to come or the input used up; or past the
stream's end where the spec ends; or failed with an error `ErrOk` allows. -/
def PassOut (data piece : ByteArray) (c k n Q : Nat) (o : Output) (base' s mx w : Nat) (pre : ByteArray)
    (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (ret : Ret) :
    Step (IS × Int32 × Ret) → Mem → Prop
  | .next (z', k', ret'), mem => ret' = ret ∧ k' = Int32.ofNat (k + piece.size) ∧ k + piece.size < n ∧
      ∃ c' y, Paused (data ++ piece) c' Q o base' s mx w pre E (fun more => run0 (piece ++ more)) (X ++ y)
        (t + UInt32.ofNat y.size) (out ++ y) z' mem
  | .done 0 (z', k', ret'), mem => ret' = ret ∧
      ((k' = Int32.ofNat (k + piece.size) ∧ k + piece.size = n ∧ ∃ c' y, Paused (data ++ piece) c' Q o base' s mx w
        pre E (fun more => run0 (piece ++ more)) (X ++ y) (t + UInt32.ofNat y.size) (out ++ y) z' mem) ∨
      ∃ pos y bytes, run0 piece = .ok () ⟨pos, out ++ y⟩ ∧ s + (out ++ y).size ≤ mx ∧ z'.part = .End ∧
        z'.output = outWith o bytes (s + (out ++ y).size) ∧
        k' = Int32.ofNat k + (Int32.ofNat ((pos + 7) / 8 - c) - Int32.ofNat (data.size - c)) ∧
        OutG base' s pre [(Q, 5800)] E (fun _ => True) bytes (out ++ y) mem)
  | .done _ (z', _, ret'), mem => ∃ e, ret' = .Err e ∧ ErrOk (run0 piece) s mx e ∧ z'.failed = true ∧
      ∃ bytes y, z'.output = outWith o bytes (s + (out ++ y).size) ∧
        OutG base' s pre [(Q, 5800)] E (fun _ => True) bytes (out ++ y) mem

/-- A pass of `update`'s loop decodes the piece `decode_piece` takes, from the
`k`-th byte of the `n` the slice holds, as the spec goes on through it. -/
theorem pass_ok {data input : ByteArray} {c Q : Nat} {o : Output} {base s mx w F : Nat} {pre : ByteArray}
    {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32} {out : ByteArray} {ret : Ret}
    (r : Array UInt8) (a0 k : Nat) (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!) (hb0 : a0 + input.size < 2 ^ 30)
    (hr : a0 + input.size ≤ r.size) (hk : k < input.size)
    (hn : (data ++ input.extract k (k + pieceLen k input.size)).size - c < 2 ^ 30) (hpre : pre.size ≤ s)
    (oq : Outq o pre s mx w)
    (hroom : base + 8 * (mx + 273) + 1024 + wide ((data ++ input.extract k (k + pieceLen k input.size)).size - c) <
      2 ^ 32)
    (hFd : 2 * ((data ++ input.extract k (k + pieceLen k input.size)).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (z, Int32.ofNat k, ret))
      (Paused data c Q o base s mx w pre E run0 X t out z)
      (PassOut data (input.extract k (k + pieceLen k input.size)) c k input.size Q o
        (base + wide ((data ++ input.extract k (k + pieceLen k input.size)).size - c)) s mx w pre E run0 X t out ret) := by
  intro mem hm
  have hL : 0 < pieceLen k input.size ∧ k + pieceLen k input.size ≤ input.size := by unfold pieceLen; omega
  have hps : (input.extract k (k + pieceLen k input.size)).size = pieceLen k input.size := by simp; omega
  have hmx : s + out.size ≤ mx := hm.choose_spec.choose_spec.2.2.2.2.2.2.2.2.2.1
  obtain ⟨⟨ri, z'⟩, mem', e, hpo⟩ := decode_piece_raw (Lc := s + (run0 (input.extract k (k + pieceLen k input.size))).state.out.size)
    r a0 (a0 + input.size) k (fun j hj => by
      have hj' := hj
      rw [hps] at hj'
      rw [Nat.add_assoc, hd (k + j) (by omega), extract_get! _ _ _ _ hj])
    (by omega) (by omega) (by rw [hps]; omega) hr (by rw [hps]; exact hL.1) hn hpre oq
    (Nat.lt_of_le_of_lt (by omega) hroom)
    (Nat.lt_of_le_of_lt (by have := Nat.min_le_left mx (s + (run0 (input.extract k (k + pieceLen k input.size))).state.out.size); omega) hroom)
    hFd hFo (CapOk.run _ _) mem hm
  rw [hps] at e
  simp only [«core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»,
    «core:deflate/FIRST_PIECE», «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len», pure_bind,
    i32_sub _ _ (Nat.le_add_right a0 input.size), Nat.add_sub_cancel_left, i32_sub _ _ (Nat.le_of_lt hk),
    show (1024 : Int32) = Int32.ofNat 1024 from rfl, TranslatedStep.i32_max k 1024 (by omega) (by decide),
    TranslatedStep.i32_min (max k 1024) (input.size - k) (by omega) (by omega), show min (max k 1024) (input.size - k) = pieceLen k input.size from rfl]
  rw [bind_ok _ _ _ _ _ _ e]
  cases ri with
  | Ok m =>
    simp only [«core:deflate/core:deflate/InflateStream::is_finished», pure_bind]
    rcases hpo with ⟨rfl, c', y, hP⟩ | ⟨pos, y, bytes, hrun, hsmx, hpart, hout, hm, hO⟩
    · have hpart : z'.part = .Body := hP.choose_spec.choose_spec.2.2.2.2.2.1
      rw [hps, i32_add, i32_beq _ _ (by omega) (by omega), hpart]
      by_cases hn' : k + pieceLen k input.size = input.size
      · rw [decide_eq_true hn']
        simp only [↓reduceIte, Bool.false_eq_true]
        exact ⟨_, _, rfl, rfl, .inl ⟨by rw [hps], by rw [hps, hn'], c', y, hP⟩⟩
      · rw [decide_eq_false hn']
        simp only [↓reduceIte, Bool.false_eq_true]
        exact ⟨_, _, rfl, rfl, by rw [hps], by rw [hps]; omega, c', y, hP⟩
    · simp only [hpart, ↓reduceIte]
      exact ⟨_, _, rfl, rfl, .inr ⟨pos, y, bytes, hrun, hsmx, hpart, hout, by rw [hm], hO⟩⟩
  | Err er => exact ⟨_, _, rfl, er, rfl, hpo⟩

end TranslatedInflateUpdate
