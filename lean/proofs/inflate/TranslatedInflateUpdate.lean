import TranslatedInflateWindow

/-!
# One call of `InflateStream::update`

A call lets the output grow by what it is asked for, then decodes its input in
pieces, each a `decode_piece` on a stream `Live` between pieces.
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

section Live
variable {fmt : «core:deflate/Format»} {data : ByteArray} {c Q : Nat} {o : Output} {base s mx w T : Nat}
  {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32} {out : ByteArray} {z : IS}
  {mem : Mem}

/-- A live stream within `mx` is live within any bound it has not passed. -/
theorem Live.allow (h : Live fmt data c Q o base s mx w T pre E run0 X t out z mem) (M : Int32) (mx' : Nat)
    (hmx : s + out.size ≤ mx') :
    Live fmt data c Q { o with max := M } base s mx' w T pre E run0 X t out
      { z with output := { z.output with max := M } } mem := by
  rcases h with ⟨a, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, -, h11, h12⟩ |
    ⟨pos, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, -, h13, h14, h15⟩
  · exact .inl ⟨a, bytes, h1, h2, h3, h4, h5, h6, by rw [h7]; rfl, h8, h9, hmx, h11, h12⟩
  · exact .inr ⟨pos, bytes, h1, h2, h3, h4, h5, h6, h7, h8, by rw [h9]; rfl, h10, h11, hmx, h13, h14, h15⟩

/-- A live stream with the frontier past `base`, no call of which stages more
than `T` bytes, is live under any higher bounds. -/
theorem Live.mono {base' T' : Nat} (h : Live fmt data c Q o base s mx w T pre E run0 X t out z mem)
    (hb : base ≤ base') (hT : T ≤ T') (hT' : T' < 2 ^ 30) :
    Live fmt data c Q o base' s mx w T' pre E run0 X t out z mem := by
  rcases h with ⟨a, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12⟩ |
    ⟨pos, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15⟩
  · exact .inl ⟨a, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12.1, h12.2.1.mono hb hT hT', h12.2.2⟩
  · exact .inr ⟨pos, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15.1.mono hb hT hT', h15.2⟩

theorem extract_tail (data : ByteArray) {d c : Nat} (h : d ≤ c) :
    (data.extract d data.size).extract (c - d) (data.extract d data.size).size = data.extract c data.size := by
  rw [ByteArray.extract_extract, ByteArray.size_extract, Nat.min_self]
  congr 1 <;> omega

/-- A live stream on `data` is live on what follows the `d` bytes it dropped,
the spec's run going on from where the run past them goes. -/
theorem Live.shift (h : Live fmt data c Q o base s mx w T pre E run0 X t out z mem) :
    ∃ d run1, d ≤ c ∧ (∀ more, run0 more = Zlib.Shift.Result.unshift (data.extract 0 d) (run1 more)) ∧
      Live fmt (data.extract d data.size) (c - d) Q o base s mx w T pre E run1 X t out z mem := by
  rcases h with ⟨a, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12⟩ |
    ⟨pos, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15⟩
  · by_cases ha : 0 < a
    · obtain ⟨run1, hr, hS⟩ := Stop.shift (a - 1) h11 (by omega)
      refine ⟨a - 1, run1, by omega, hr, .inl ⟨a - (a - 1), bytes, by omega, by simp; omega,
        by rw [h3]; congr 1; omega, by rw [extract_tail data (by omega)]; exact h4, h5, h6, h7, h8, h9, h10, hS,
        by have := h12.1; simp; omega, h12.2.1, fun st h => h12.2.2.1 _ (by rw [hr, h]; rfl),
        h12.2.2.2.imp id fun ⟨hd, hr⟩ => ⟨ByteArray.extract_eq_empty_iff.mpr (by simp [hd]), hr⟩⟩⟩
    · have he : data.extract 0 0 = .empty := ByteArray.extract_eq_empty_iff.mpr (by omega)
      refine ⟨0, run0, Nat.zero_le _, fun more => ?_, ?_⟩
      · rw [he]
        cases run0 more <;> rfl
      · rw [ByteArray.extract_zero_size, Nat.sub_zero]
        exact .inl ⟨a, bytes, h1, h2, h3, h4, h5, h6, h7, h8, h9, h10, h11, h12⟩
  · have hd : (data.extract 0 (pos / 8)).size = pos / 8 := by simp; omega
    refine ⟨pos / 8, fun _ => .ok () ⟨pos - 8 * (pos / 8), out⟩, by omega, fun more => ?_,
      .inr ⟨pos - 8 * (pos / 8), bytes, by omega, fun _ => rfl, by simp; omega, by simp; omega,
        by rw [extract_tail data (by omega)]; exact h5, h6, h7, h8, h9, h10, h11, h12, h13, h14, h15⟩⟩
    rw [h2 more]
    simp only [Zlib.Shift.Result.unshift, hd]
    congr 2
    omega

/-- `keep_window` on a live stream whose output starts at 0, where `base`
counts for its output, keeps it live, on its last `keptOf` bytes: the spec's
run from there is the run from the whole output, with the bytes dropped put
back. -/
theorem Live.keep {F : Nat} (h : Live fmt data c Q o base 0 mx w T .empty E run0 X t out z mem)
    (oq : Outq o .empty 0 mx w) (hw15 : w ≤ 2 ^ 15) (hb : 8 * (out.size + 273) ≤ base) :
    ∃ bytes' mem' run1, «core:deflate/core:deflate/Output::keep_window» z.output mem F =
        .ok (((), outWith o bytes' (TranslatedInflateWindow.keptOf w out.size)), mem') ∧
      (∀ more, run0 more = Zlib.Window.Result.prepend
        (out.extract 0 (out.size - TranslatedInflateWindow.keptOf w out.size)) (run1 more)) ∧
      Live fmt data c Q o base 0 mx w T .empty E run1 X t
        (out.extract (out.size - TranslatedInflateWindow.keptOf w out.size) out.size)
        { z with output := outWith o bytes' (TranslatedInflateWindow.keptOf w out.size) } mem' := by
  obtain ⟨hk1, -, hk3⟩ := TranslatedInflateWindow.keptOf_le w out.size
  obtain ⟨bytes, hout, Sp, C, kc, hSt, hSQ, hO0⟩ := h.outS
  obtain ⟨mem', e, hO, hcells, hsz, hQ⟩ := TranslatedInflateWindow.keep_window_ok (F := F) oq hw15 hO0
    (Nat.le_trans hb (by rw [Nat.add_assoc]; exact Nat.le_add_right _ _))
  have hO' : OutS base T Q z.staging 0 .empty E bytes
      (out.extract (out.size - TranslatedInflateWindow.keptOf w out.size) out.size) mem' := ⟨Sp, C, kc, hSt, hSQ, hO⟩
  have hsplit : out = out.extract 0 (out.size - TranslatedInflateWindow.keptOf w out.size) ++
      out.extract (out.size - TranslatedInflateWindow.keptOf w out.size) out.size :=
    (Zlib.Shift.extract_split out (Nat.sub_le _ _)).symm
  have hxs : (out.extract (out.size - TranslatedInflateWindow.keptOf w out.size) out.size).size =
      TranslatedInflateWindow.keptOf w out.size := by simp; omega
  have he : «core:deflate/core:deflate/Output::keep_window» z.output mem F =
      .ok (((), outWith o bytes (TranslatedInflateWindow.keptOf w out.size)), mem') := by
    rw [hout, Nat.zero_add]; exact e
  rcases h with ⟨a, _, h1, h2, h3, h4, h5, h6, -, h8, h9, h10, h11, hN, -, hsh, hfr⟩ |
    ⟨pos, _, h1, h2, h3, h4, h5, h6, h7, h8, -, h10, h11, h12, h13, h14, -, hst⟩
  · rw [hsplit] at h11
    obtain ⟨run1, hr, hS⟩ := Stop.drop h11 (by
      rcases hk3 with hk | hk
      · exact .inl (by simp; omega)
      · exact .inr (by rw [hxs, hk]; exact Nat.le_refl w))
    exact ⟨bytes, mem', run1, he, hr, .inl ⟨a, bytes, h1, h2, h3, h4, h5, h6, by rw [hxs, Nat.zero_add], h8, h9,
      by rw [hxs]; omega, Supported.tabs (Stop.supported (List.mem_singleton_self _)) hS hsz (hQ _ (tabs_held Q Sp C)),
      hN, hO', fun st h => hsh _ (by rw [hr, h]; rfl), hfr⟩⟩
  · refine ⟨bytes, mem', fun _ => .ok () ⟨pos, out.extract (out.size - TranslatedInflateWindow.keptOf w out.size)
      out.size⟩, he, fun more => ?_, .inr ⟨pos, bytes, h1, fun _ => rfl, h3, h4, h5, h6, h7, h8,
        by rw [hxs, Nat.zero_add], h10, h11, by rw [hxs]; omega, h13, h14, hO', hst⟩⟩
    rw [h2 more]
    simp only [Zlib.Window.Result.prepend]
    rw [← hsplit]

end Live

/-- The length of the piece the loop decodes once `k` of `n` bytes are
consumed: as many as it consumed, at least `FIRST_PIECE`, at most what is left. -/
def pieceLen (k n : Nat) : Nat := min (min (max k 1024) 65536) (n - k)

/-- The most bytes a call of `update` stages: those a live stream keeps
unread, and the piece after them. -/
def stageMax : Nat := unreadBits / 8 + 65536

theorem pieceLen_le (k n : Nat) : pieceLen k n ≤ 65536 := by unfold pieceLen; omega

/-- What a live stream keeps unread, and a piece after it, fit in `stageMax`. -/
theorem stage_le {u p T : Nat} (hu : u ≤ unreadBits / 8) (hp : p ≤ 65536) (hT : stageMax ≤ T) : u + p ≤ T := by
  unfold stageMax at hT
  generalize unreadBits / 8 = x at hu hT
  omega

abbrev Ret := «core:prelude/option.wado/Result<core:deflate/Inflated,core:deflate/DeflateError>»

/-- How a pass of `update`'s loop leaves a stream `Live` on `data` from `c`,
`k` of the `n` bytes of its input consumed, given the piece it decodes: live
again past the piece, the next pass to come or the input used up; or `Done`
where the spec's blocks end; or failed as `Bad` allows. -/
def PassOut (fmt : «core:deflate/Format») (data piece : ByteArray) (k n Q : Nat) (o : Output) (base s mx w T : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (ret : Ret) :
    Step (IS × Int32 × Ret) → Mem → Prop
  | .next (z', k', ret'), mem => ret' = ret ∧ k' = Int32.ofNat (k + piece.size) ∧ k + piece.size < n ∧
      ∃ c' y, Live fmt (data ++ piece) c' Q o base s mx w T pre E (fun more => run0 (piece ++ more)) (X ++ y)
        (t + UInt32.ofNat y.size) (out ++ y) z' mem
  | .done 0 (z', k', ret'), mem => ret' = ret ∧
      ((k' = Int32.ofNat (k + piece.size) ∧ k + piece.size = n ∧ ∃ c' y, Live fmt (data ++ piece) c' Q o base s mx w
        T pre E (fun more => run0 (piece ++ more)) (X ++ y) (t + UInt32.ofNat y.size) (out ++ y) z' mem) ∨
      ∃ pos y bytes, run0 piece = .ok () ⟨pos, out ++ y⟩ ∧ s + (out ++ y).size ≤ mx ∧
        Done fmt (data ++ piece) ((pos + 7) / 8) (X ++ y) (t + UInt32.ofNat y.size) z' ∧
        z'.output = outWith o bytes (s + (out ++ y).size) ∧ OutS base T Q z'.staging s pre E bytes (out ++ y) mem)
  | .done 1 (z', _, ret'), mem => ∃ e, ret' = .Err e ∧ Bad fmt (data ++ piece) (run0 piece) s mx out X t e ∧
      z'.failed = true ∧ ∃ bytes y, z'.output = outWith o bytes (s + (out ++ y).size) ∧
        OutS base T Q z'.staging s pre E bytes (out ++ y) mem
  | .done _ _, _ => False

/-- Where a pass of `update`'s loop goes from the `k`-th of `n` bytes, given
what `decode_piece` returned: on, or out with exit 0 at the stream's end or
the input's, or out with exit 1 on an error. -/
def passRes (n k : Nat) (ret : Ret) : RI × IS → Step (IS × Int32 × Ret)
  | (.Ok m, z') =>
    if (match z'.part with | .End => true | _ => false) || (Int32.ofNat k + m == Int32.ofNat n) then
      .done 0 (z', Int32.ofNat k + m, ret)
    else .next (z', Int32.ofNat k + m, ret)
  | (.Err er, z') => .done 1 (z', Int32.ofNat k, .Err er)

/-- A pass of `update`'s loop goes where `passRes` says. -/
theorem pass_eq {input : ByteArray} {z z' : IS} {ri : RI} {ret : Ret} {mem mem' : Mem} {F : Nat}
    (r : Array UInt8) (a0 k : Nat) (hb : a0 + input.size < 2 ^ 30) (hk : k ≤ input.size)
    (e : «core:deflate/core:deflate/InflateStream::decode_piece» z
      { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (Int32.ofNat k)
      (Int32.ofNat (pieceLen k input.size)) mem F = .ok ((ri, z'), mem')) :
    «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (z, Int32.ofNat k, ret) mem F =
      .ok (passRes input.size k ret (ri, z'), mem') := by
  simp only [«core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»,
    «core:deflate/FIRST_PIECE», «core:deflate/LAST_PIECE», pure_bind,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len»,
    i32_sub _ _ (Nat.le_add_right a0 input.size), Nat.add_sub_cancel_left, i32_sub _ _ hk,
    show (1024 : Int32) = Int32.ofNat 1024 from rfl, TranslatedStep.i32_max k 1024 (by omega) (by decide),
    show (65536 : Int32) = Int32.ofNat 65536 from rfl,
    TranslatedStep.i32_min (max k 1024) 65536 (by omega) (by decide),
    TranslatedStep.i32_min (min (max k 1024) 65536) (input.size - k) (by omega) (by omega),
    show min (min (max k 1024) 65536) (input.size - k) = pieceLen k input.size from rfl]
  rw [bind_ok _ _ _ _ _ _ e]
  cases ri with
  | Ok m =>
    simp only [«core:deflate/core:deflate/InflateStream::is_finished», pure_bind, passRes]
    cases z'.part <;> simp <;> first | rfl | (split <;> rfl)
  | Err er => rfl

/-- A pass of `update`'s loop, once `decode_piece` leaves the piece from the
`k`-th byte as `PieceOut` says, leaves as `PassOut` says. -/
theorem pass_of_piece {fmt : «core:deflate/Format»} {data input : ByteArray} {c Q : Nat} {o : Output}
    {base s mx w T F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} {ret : Ret} {z z' : IS} {ri : RI} {mem mem' : Mem} (r : Array UInt8) (a0 k : Nat)
    (hb : a0 + input.size < 2 ^ 30) (hk : k ≤ input.size)
    (e : «core:deflate/core:deflate/InflateStream::decode_piece» z
      { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (Int32.ofNat k)
      (Int32.ofNat (pieceLen k input.size)) mem F = .ok ((ri, z'), mem'))
    (hpo : PieceOut fmt data (input.extract k (k + pieceLen k input.size)) c Q o base s mx w T pre E run0 X t out
      (ri, z') mem') :
    ∃ res, «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (z, Int32.ofNat k, ret) mem F =
        .ok (res, mem') ∧
      PassOut fmt data (input.extract k (k + pieceLen k input.size)) k input.size Q o base s mx w T pre E run0 X t out
        ret res mem' := by
  have hL : k < input.size → 0 < pieceLen k input.size := by unfold pieceLen; omega
  have hL2 : k + pieceLen k input.size ≤ input.size := by unfold pieceLen; omega
  have hps : (input.extract k (k + pieceLen k input.size)).size = pieceLen k input.size := by simp; omega
  refine ⟨_, pass_eq r a0 k hb hk e, ?_⟩
  cases ri with
  | Ok m =>
    have hcase : (m = Int32.ofNat (input.extract k (k + pieceLen k input.size)).size ∧
        (z'.part = .Body ∨ z'.part = .Trailer) ∧ ∃ c' y, Live fmt (data ++ input.extract k (k + pieceLen k input.size))
          c' Q o base s mx w T pre E
          (fun more => run0 (input.extract k (k + pieceLen k input.size) ++ more)) (X ++ y) (t + UInt32.ofNat y.size)
          (out ++ y) z' mem') ∨
        ∃ pos y bytes, run0 (input.extract k (k + pieceLen k input.size)) = .ok () ⟨pos, out ++ y⟩ ∧
          s + (out ++ y).size ≤ mx ∧
          Done fmt (data ++ input.extract k (k + pieceLen k input.size)) ((pos + 7) / 8) (X ++ y)
            (t + UInt32.ofNat y.size) z' ∧
          z'.output = outWith o bytes (s + (out ++ y).size) ∧
          OutS base T Q z'.staging s pre E bytes (out ++ y) mem' := by
      rcases hpo with ⟨hm, c', y, hP⟩ | ⟨pos, y, bytes, hrun, hsmx, hout, hO, hT⟩
      · exact .inl ⟨hm, .inl hP.choose_spec.choose_spec.2.2.2.2.2.1, c', y, .inl hP⟩
      · rcases hT with ⟨hz, hpart, -⟩ | ⟨hz, h4, hck, hpart, -⟩ | ⟨hm, hP⟩
        · exact .inr ⟨pos, y, bytes, hrun, hsmx, ⟨hpart, .inl hz⟩, hout, hO⟩
        · exact .inr ⟨pos, y, bytes, hrun, hsmx, ⟨hpart, .inr ⟨hz, h4, hck⟩⟩, hout, hO⟩
        · exact .inl ⟨hm, .inr hP.choose_spec.choose_spec.2.2.2.2.2.2.2.1, _, y, .inr hP⟩
    rcases hcase with ⟨rfl, hpart, c', y, hP⟩ | ⟨pos, y, bytes, hrun, hsmx, hD, hout, hO⟩
    · simp only [passRes]
      rw [hps, i32_add, i32_beq _ _ (by omega) (by omega)]
      rcases hpart with hpart | hpart <;> rw [hpart] <;> by_cases hn' : k + pieceLen k input.size = input.size
      all_goals first
        | (rw [decide_eq_true hn']; simp only [Bool.false_or, ↓reduceIte]
           exact ⟨rfl, .inl ⟨by rw [hps], by rw [hps, hn'], c', y, hP⟩⟩)
        | (rw [decide_eq_false hn']; simp only [Bool.false_or, Bool.false_eq_true, ↓reduceIte]
           exact ⟨rfl, by rw [hps], by rw [hps]; omega, c', y, hP⟩)
    · simp only [passRes, hD.1, Bool.true_or, ↓reduceIte]
      exact ⟨rfl, .inr ⟨pos, y, bytes, hrun, hsmx, hD, hout, hO⟩⟩
  | Err er => exact ⟨er, rfl, hpo⟩

theorem room_mono {b n m : Nat} (hn : n ≤ m) (h : b + 8 * (m + 273) + 1024 < 2 ^ 32) :
    b + 8 * (n + 273) + 1024 < 2 ^ 32 :=
  Nat.lt_of_le_of_lt (Nat.add_le_add_right (Nat.add_le_add_left (Nat.mul_le_mul_left 8 (Nat.add_le_add_right hn 273)) b)
    1024) h

theorem room_mem {b T M : Nat} (h : 2 * (b + 4 * T + 1024) + M + 1024 < 2 ^ 32) :
    b + 4 * T + 1024 + M + 1024 < 2 ^ 32 := by
  generalize b + 4 * T + 1024 = x at h ⊢
  omega

/-- A pass of `update`'s loop decodes the piece `decode_piece` takes, from the
`k`-th byte of the `n` the slice holds, as the spec goes on through it. -/
theorem pass_ok {fmt : «core:deflate/Format»} {data input : ByteArray} {c Q : Nat} {o : Output}
    {base s mx L w T T' F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} {ret : Ret} (r : Array UInt8) (a0 k : Nat) (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!)
    (hb0 : a0 + input.size < 2 ^ 30) (hr : a0 + input.size ≤ r.size) (hk : k ≤ input.size)
    (hn : (data ++ input.extract k (k + pieceLen k input.size)).size - c ≤ T') (hT : T ≤ T') (hT' : T' < 2 ^ 30)
    (hpre : pre.size ≤ s) (oq : Outq o pre s mx w)
    (hrest : (Zlib.Result.state (run0 (input.extract k input.size))).out.size ≤ L)
    (hroom : 2 * (base + 4 * T' + 1024) + 8 * (min mx (s + L) + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ input.extract k (k + pieceLen k input.size)).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (z, Int32.ofNat k, ret))
      (Live fmt data c Q o base s mx w T pre E run0 X t out z)
      (PassOut fmt data (input.extract k (k + pieceLen k input.size)) k input.size Q o base s mx w T' pre E run0 X t out
        ret) := by
  intro mem hm
  have hL2 : k + pieceLen k input.size ≤ input.size := by unfold pieceLen; omega
  have hps : (input.extract k (k + pieceLen k input.size)).size = pieceLen k input.size := by simp; omega
  have hmx : s + out.size ≤ mx := hm.bound
  have hcap : CapOk (run0 (input.extract k (k + pieceLen k input.size))) s (s + L) := by
    obtain ⟨y, hy⟩ := hm.prefix
      (input.extract k (k + pieceLen k input.size)) (input.extract (k + pieceLen k input.size) input.size)
    rw [ByteArray.extract_append_extract, Nat.min_eq_left (by omega), Nat.max_eq_right hL2] at hy
    have := congrArg ByteArray.size hy
    rw [ByteArray.size_append] at this
    unfold CapOk; omega
  have hout := hm.out_le (input.extract k input.size)
  have hmin : s + out.size ≤ min mx (s + L) := Nat.le_min.mpr ⟨hmx, by omega⟩
  obtain ⟨⟨ri, z'⟩, mem', e, hpo⟩ :=
    decode_piece_live (Lc := s + L) r a0 (a0 + input.size) k (fun j hj => by
      have hj' := hj
      rw [hps] at hj'
      rw [Nat.add_assoc, hd (k + j) (by omega), extract_get! _ _ _ _ hj])
    (by omega) (by omega) (by rw [hps]; omega) hr hn hT hT' hpre oq
    (room_mono hmin hroom) (room_mem hroom) hFd hFo hcap mem hm
  rw [hps] at e
  obtain ⟨res, e', hpo'⟩ := pass_of_piece r a0 k hb0 hk e hpo
  exact ⟨res, mem', e', hpo'⟩

/-- A stream `Live` once `update`'s loop has consumed `k` bytes of `input`:
live on `data` and those bytes, the run going on through them, with what it
wrote of them `y`. -/
def Mid (fmt : «core:deflate/Format») (data input : ByteArray) (k Q : Nat) (o : Output) (base s mx w T : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (z : IS)
    (mem : Mem) : Prop :=
  ∃ c y, Live fmt (data ++ input.extract 0 k) c Q o base s mx w T pre E (fun more => run0 (input.extract 0 k ++ more))
    (X ++ y) (t + UInt32.ofNat y.size) (out ++ y) z mem

/-- How `update`'s loop leaves: all of `input` consumed and the stream `Mid`;
or the stream `Done` where the spec's blocks end on a prefix of `input`; or
failed on one as `Bad` allows. -/
def LoopOut (fmt : «core:deflate/Format») (data input : ByteArray) (Q : Nat) (o : Output) (base s mx w T : Nat)
    (pre : ByteArray) (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) (ret : Ret) :
    Nat × (IS × Int32 × Ret) → Mem → Prop
  | (0, (z', k', ret')), mem => ret' = ret ∧
      ((k' = Int32.ofNat input.size ∧ Mid fmt data input input.size Q o base s mx w T pre E run0 X t out z' mem) ∨
      ∃ j pos y bytes, j ≤ input.size ∧
        run0 (input.extract 0 j) = .ok () ⟨pos, out ++ y⟩ ∧ s + (out ++ y).size ≤ mx ∧
        Done fmt (data ++ input.extract 0 j) ((pos + 7) / 8) (X ++ y) (t + UInt32.ofNat y.size) z' ∧
        z'.output = outWith o bytes (s + (out ++ y).size) ∧ OutS base T Q z'.staging s pre E bytes (out ++ y) mem)
  | (1, (z', _, ret')), mem => ∃ j e y bytes, j ≤ input.size ∧ ret' = .Err e ∧
      Bad fmt (data ++ input.extract 0 j) (run0 (input.extract 0 j)) s mx out X t e ∧ z'.failed = true ∧
      z'.output = outWith o bytes (s + (out ++ y).size) ∧ OutS base T Q z'.staging s pre E bytes (out ++ y) mem
  | _, _ => False

theorem extract_join (input : ByteArray) {k j : Nat} (h : k ≤ j) :
    input.extract 0 k ++ input.extract k j = input.extract 0 j := by
  rw [ByteArray.extract_append_extract, Nat.zero_min, Nat.max_eq_right h]

/-- A stream paused past a piece that follows the `k` bytes `Mid` consumed is
`Mid` past the piece. -/
theorem Mid.of_live {fmt : «core:deflate/Format»} {data input : ByteArray} {k j c Q : Nat} {o : Output}
    {base s mx w T : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X y y' : ByteArray} {t : UInt32}
    {out : ByteArray} {z : IS} {mem : Mem} (hkj : k ≤ j)
    (h : Live fmt (data ++ input.extract 0 k ++ input.extract k j) c Q o base s mx w T pre E
      (fun more => run0 (input.extract 0 k ++ (input.extract k j ++ more))) (X ++ y ++ y')
      (t + UInt32.ofNat y.size + UInt32.ofNat y'.size) (out ++ y ++ y') z mem) :
    Mid fmt data input j Q o base s mx w T pre E run0 X t out z mem := by
  refine ⟨c, y ++ y', ?_⟩
  have hr : (fun more => run0 (input.extract 0 k ++ (input.extract k j ++ more))) =
      fun more => run0 (input.extract 0 j ++ more) :=
    funext fun more => by rw [← ByteArray.append_assoc, extract_join input hkj]
  rw [ByteArray.append_assoc, extract_join input hkj, hr, ByteArray.append_assoc, ByteArray.append_assoc,
    UInt32.add_assoc, ← UInt32.ofNat_add, ← ByteArray.size_append] at h
  exact h

/-- A pass of `update`'s loop past the `k` bytes `Mid` consumed leaves it
`Mid` further on, the next pass to come, or leaving as `LoopOut` says. -/
theorem pass_step {fmt : «core:deflate/Format»} {data input : ByteArray} {Q : Nat} {o : Output}
    {base s mx w T : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} {ret : Ret} {k : Nat} {y : ByteArray} {res : Step (IS × Int32 × Ret)} {mem : Mem}
    (hk : k ≤ input.size)
    (hpo : PassOut fmt (data ++ input.extract 0 k) (input.extract k (k + pieceLen k input.size)) k input.size Q o base
      s mx w T pre E (fun more => run0 (input.extract 0 k ++ more)) (X ++ y) (t + UInt32.ofNat y.size) (out ++ y) ret
      res mem) :
    match res with
    | .next st => ∃ k', k < k' ∧ k' < input.size ∧ st.2.1 = Int32.ofNat k' ∧ st.2.2 = ret ∧
        Mid fmt data input k' Q o base s mx w T pre E run0 X t out st.1 mem
    | .done e st => LoopOut fmt data input Q o base s mx w T pre E run0 X t out ret (e, st) mem := by
  have hL : k < input.size → 0 < pieceLen k input.size := by unfold pieceLen; omega
  have hL2 : k + pieceLen k input.size ≤ input.size := by unfold pieceLen; omega
  have hps : (input.extract k (k + pieceLen k input.size)).size = pieceLen k input.size := by simp; omega
  have hj : input.extract 0 k ++ input.extract k (k + pieceLen k input.size) =
      input.extract 0 (k + pieceLen k input.size) := extract_join input (by omega)
  cases res with
  | next st' =>
    obtain ⟨z', k', ret''⟩ := st'
    obtain ⟨hr', hk', hlt, c', y', hP'⟩ := hpo
    rw [hps] at hk' hlt
    exact ⟨k + pieceLen k input.size, by omega, hlt, hk', hr', Mid.of_live (by omega) hP'⟩
  | done ex st' =>
    obtain ⟨z', k', ret''⟩ := st'
    cases ex with
    | zero =>
      obtain ⟨hr', hpo⟩ := hpo
      rcases hpo with ⟨hk', hn', c', y', hP'⟩ | ⟨pos, y', bytes, hrun, hsmx, hdone, hout, hO⟩
      · rw [hps] at hk' hn'
        refine ⟨hr', .inl ⟨by rw [hk', hn'], ?_⟩⟩
        rw [← hn']
        exact Mid.of_live (by omega) hP'
      · dsimp only at hrun
        rw [hj, ByteArray.append_assoc] at hrun
        rw [ByteArray.append_assoc (a := out)] at hsmx hout hO
        rw [ByteArray.append_assoc, hj, ByteArray.append_assoc, UInt32.add_assoc, ← UInt32.ofNat_add,
          ← ByteArray.size_append] at hdone
        exact ⟨hr', .inr ⟨_, pos, y ++ y', bytes, hL2, hrun, hsmx, hdone, hout, hO⟩⟩
    | succ n =>
      cases n with
      | succ => exact hpo.elim
      | zero => ?_
      obtain ⟨er, hr', hE, hf, bytes, y', hout, hO⟩ := hpo
      dsimp only at hE
      rw [hj, ByteArray.append_assoc, hj] at hE
      rw [ByteArray.append_assoc (a := out)] at hout hO
      exact ⟨_, er, y ++ y', bytes, hL2, hr', hE.cat, hf, hout, hO⟩

/-- `update`'s loop, with fuel `G` left, decodes the rest of its input piece by
piece from the `k0`-th byte, as the spec goes on through it. -/
theorem loopN_ok {fmt : «core:deflate/Format»} {data input : ByteArray} {Q : Nat} {o : Output}
    {base s mx L w T F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} {ret : Ret} {z : IS} (r : Array UInt8) (a0 k0 G : Nat)
    (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!) (hb0 : a0 + input.size < 2 ^ 30)
    (hr : a0 + input.size ≤ r.size) (hk0 : k0 < input.size ∨ k0 = 0 ∧ input.size = 0) (hT : stageMax ≤ T) (hT' : T < 2 ^ 30)
    (hpre : pre.size ≤ s) (oq : Outq o pre s mx w) (hrest : (Zlib.Result.state (run0 input)).out.size ≤ L)
    (hroom : 2 * (base + 4 * T + 1024) + 8 * (min mx (s + L) + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ input).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) (hG : input.size - k0 < G) :
    Reaches F (loopN
        («core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»
          { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) }) G (z, Int32.ofNat k0, ret))
      (Mid fmt data input k0 Q o base s mx w T pre E run0 X t out z)
      (LoopOut fmt data input Q o base s mx w T pre E run0 X t out ret) := by
  have hsz : (data ++ input).size = data.size + input.size := ByteArray.size_append
  refine fun mem hm => loopN_measure _ (fun m st mem => ∃ k, m = input.size - k ∧ (k < input.size ∨ k = 0 ∧ input.size = 0) ∧
      st.2.1 = Int32.ofNat k ∧ st.2.2 = ret ∧ Mid fmt data input k Q o base s mx w T pre E run0 X t out st.1 mem) _ F
    (fun m st => ?_) G (input.size - k0) _ hG mem ⟨k0, rfl, hk0, rfl, rfl, hm⟩
  obtain ⟨z, kk, ret'⟩ := st
  rintro mem ⟨k, rfl, hk, hkk, hret, c, y, hP⟩
  dsimp only at hkk hret
  subst hkk hret
  have hkle : k ≤ input.size := by omega
  have hL : k + pieceLen k input.size ≤ input.size := by unfold pieceLen; omega
  have hD : (data ++ input.extract 0 k ++ input.extract k (k + pieceLen k input.size)).size ≤ (data ++ input).size := by
    simp only [ByteArray.size_append, ByteArray.size_extract]; omega
  have hn : (data ++ input.extract 0 k ++ input.extract k (k + pieceLen k input.size)).size - c ≤ T := by
    have hs : (data ++ input.extract 0 k ++ input.extract k (k + pieceLen k input.size)).size =
        (data ++ input.extract 0 k).size + pieceLen k input.size := by
      simp only [ByteArray.size_append, ByteArray.size_extract]; omega
    rw [hs]
    exact Nat.le_trans (by omega) (stage_le hP.unread (pieceLen_le k input.size) hT)
  have hrest' : (Zlib.Result.state (run0 (input.extract 0 k ++ input.extract k input.size))).out.size ≤ L := by
    rw [extract_join input hkle, ByteArray.extract_zero_size]; exact hrest
  have hFd' : 2 * ((data ++ input.extract 0 k ++ input.extract k (k + pieceLen k input.size)).size * 8 + 2 ^ 16) < F :=
    Nat.lt_of_le_of_lt (Nat.mul_le_mul_left 2 (Nat.add_le_add_right (Nat.mul_le_mul_right 8 hD) _)) hFd
  obtain ⟨res, mem', e, hpo⟩ := pass_ok (data := data ++ input.extract 0 k) (z := z) (ret := ret') r a0 k hd hb0
    hr hkle hn (Nat.le_refl T) hT' hpre oq hrest' hroom hFd' hFo mem hP
  refine ⟨res, mem', e, ?_⟩
  have hs := pass_step hkle hpo
  cases res with
  | next st' =>
    obtain ⟨k', hkk', hlt, hk', hr', hM⟩ := hs
    exact ⟨input.size - k', by omega, k', rfl, .inl hlt, hk', hr', hM⟩
  | done ex st' => exact hs

/-- `update`'s loop decodes all of its input, piece by piece, from a stream
paused before it, as the spec goes on through it. -/
theorem loop_ok {fmt : «core:deflate/Format»} {data input : ByteArray} {Q : Nat} {o : Output}
    {base s mx L w T F : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} {ret : Ret} {z : IS} (r : Array UInt8) (a0 : Nat)
    (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!) (hb0 : a0 + input.size < 2 ^ 30)
    (hr : a0 + input.size ≤ r.size) (hT : stageMax ≤ T)
    (hT' : T < 2 ^ 30) (hpre : pre.size ≤ s) (oq : Outq o pre s mx w) (hrest : (Zlib.Result.state (run0 input)).out.size ≤ L)
    (hroom : 2 * (base + 4 * T + 1024) + 8 * (min mx (s + L) + 273) + 1024 < 2 ^ 32)
    (hFd : 2 * ((data ++ input).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) (hFn : input.size < F) :
    Reaches F (Wado.loop (z, Int32.ofNat 0, ret)
        («core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»
          { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) }))
      (Mid fmt data input 0 Q o base s mx w T pre E run0 X t out z)
      (LoopOut fmt data input Q o base s mx w T pre E run0 X t out ret) :=
  fun mem hm => loopN_ok r a0 0 F hd hb0 hr
    (if h0 : input.size = 0 then .inr ⟨rfl, h0⟩ else .inl (by omega)) hT hT' hpre oq hrest hroom hFd hFo (by omega) mem hm

/-- A live stream is `Mid` before its loop consumes anything. -/
theorem Mid.start {fmt : «core:deflate/Format»} {data input : ByteArray} {c Q : Nat} {o : Output}
    {base s mx w T : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} {z : IS} {mem : Mem} (h : Live fmt data c Q o base s mx w T pre E run0 X t out z mem) :
    Mid fmt data input 0 Q o base s mx w T pre E run0 X t out z mem := by
  refine ⟨c, .empty, ?_⟩
  have he : input.extract 0 0 = .empty := ByteArray.extract_eq_empty_iff.mpr (by omega)
  have hr : (fun more => run0 (ByteArray.empty ++ more)) = run0 :=
    funext fun more => by rw [ByteArray.empty_append]
  rw [he, ByteArray.append_empty, hr, ByteArray.append_empty, ByteArray.append_empty, ByteArray.size_empty]
  simpa using h

/-- The bound `allow` sets leaves room for a symbol under `i32`. -/
theorem Outq.allow {o : Output} {pre : ByteArray} {s mx w : Nat} (oq : Outq o pre s mx w) (n more : Nat)
    (hn : n + 273 < 2 ^ 31) :
    Outq { o with max := Int32.ofNat (allowed n more) } pre s (allowed n more) w :=
  ⟨oq.hs, oq.hpre, rfl, oq.hwin, oq.hw31, by unfold allowed; omega⟩

/-- The list `update` returns, holding `y`. -/
def listOf (y : ByteArray) : «core:prelude/list.wado/List<u8>» := { repr := y.data, used := Int32.ofNat y.size }

/-- How a call of `update` on `input` leaves, from a stream live on `data`
within `mx` with the output `out`: all of `input` consumed, its output `y`
returned, and the stream live on the window `keptOf` keeps of `out ++ y`, the
spec's run going on through it; or `Done` where the spec's blocks end on a
prefix of `input`; or failed on one as `Bad` allows. -/
def CallOut (fmt : «core:deflate/Format») (data input : ByteArray) (Q : Nat) (o : Output) (base mx w T : Nat)
    (E : List (Nat × Nat)) (run0 : Run) (X : ByteArray) (t : UInt32) (out : ByteArray) : Ret × IS → Mem → Prop
  | (.Ok r, z'), mem =>
      (∃ c y run1, r.output = listOf y ∧ r.consumed = Int32.ofNat input.size ∧
        (∀ more, run0 (input ++ more) = Zlib.Window.Result.prepend
          ((out ++ y).extract 0 ((out ++ y).size - TranslatedInflateWindow.keptOf w (out ++ y).size)) (run1 more)) ∧
        Live fmt (data ++ input) c Q o base 0 mx w T .empty E run1 (X ++ y) (t + UInt32.ofNat y.size)
          ((out ++ y).extract ((out ++ y).size - TranslatedInflateWindow.keptOf w (out ++ y).size) (out ++ y).size)
          z' mem) ∨
      ∃ j pos y, j ≤ input.size ∧ run0 (input.extract 0 j) = .ok () ⟨pos, out ++ y⟩ ∧ r.output = listOf y ∧
        Done fmt (data ++ input.extract 0 j) ((pos + 7) / 8) (X ++ y) (t + UInt32.ofNat y.size) z'
  | (.Err e, z'), _ => ∃ j, j ≤ input.size ∧
      Bad fmt (data ++ input.extract 0 j) (run0 (input.extract 0 j)) 0 mx out X t e ∧ z'.failed = true

theorem room_29 {p m : Nat} (h : p + 8 * (m + 273) + 1024 < 2 ^ 32) : m + 273 < 2 ^ 29 :=
  Nat.lt_of_mul_lt_mul_left (a := 8) (Nat.lt_of_le_of_lt (Nat.le_add_left _ p)
    (Nat.lt_of_le_of_lt (Nat.le_add_right _ 1024) h))

theorem keep_base {b n m : Nat} (hb : 8 * (m + 273) ≤ b) (hn : n ≤ m) : 8 * (n + 273) ≤ b :=
  Nat.le_trans (Nat.mul_le_mul_left 8 (Nat.add_le_add_right hn 273)) hb

theorem extract_append_size (a b : ByteArray) : (a ++ b).extract a.size (a ++ b).size = b := by
  rw [ByteArray.extract_append, ByteArray.extract_eq_empty_iff.mpr (by omega), ByteArray.empty_append]
  simp


/-- `to_list_of` from where the output `out` ends copies what follows it. -/
theorem to_list_of_out {o : Output} {base : Nat} {S : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : TranslatedInflateReserve.Arr} {out y : ByteArray} {mem : Mem} {F : Nat}
    (hO : OutG base 0 .empty S E Fr bytes (out ++ y) mem) (hs : (out ++ y).size < 2 ^ 30) (hF : 2 ^ 31 < F) :
    «core:linear/core:linear/LinearArray<u8>::to_list_of<u8>» (outWith o bytes (out ++ y).size).bytes
      (Int32.ofNat out.size) (outWith o bytes (out ++ y).size).len mem F = .ok (listOf y, mem) := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, -, -, -, hH⟩ := hO
  rw [Nat.zero_add] at e3
  rw [Nat.add_zero] at hH
  have hRet := TranslatedInflateGzip.to_list_of_returns (input := bytes) (data := out ++ y) (Pi := P) (F := F)
    (by simp only [e1]) e2 e3 (by omega) (a := out.size) (b := (out ++ y).size) (by simp) (Nat.le_refl _) hs
    (by omega) mem hH
  rw [extract_append_size, show (out ++ y).size - out.size = y.size by simp] at hRet
  exact hRet

/-- `update` lets the output grow by `more`, runs its loop, and returns what
the loop returned on an exit of 1; otherwise what the output gained, its
window kept. -/
theorem update_eq {input : ByteArray} {z z' : IS} {k' : Int32} {ret' : Ret} {ex m more F : Nat} {mem mem' : Mem}
    (r : Array UInt8) (a0 : Nat) (hl : z.output.len = Int32.ofNat m) (hm : m + 273 < 2 ^ 31) (hmore : more < 2 ^ 31)
    (e : Wado.loop ({ z with output := { z.output with max := Int32.ofNat (allowed m more) } }, 0, default)
        («core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»
          { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) }) mem F =
      .ok ((ex, z', k', ret'), mem')) :
    «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (Int32.ofNat more) mem F =
      (if ex == 1 then pure (ret', z') else do
        let decoded ← «core:linear/core:linear/LinearArray<u8>::to_list_of<u8>» z'.output.bytes (Int32.ofNat m)
          z'.output.len
        let (_, o') ← «core:deflate/core:deflate/Output::keep_window» z'.output
        pure (.Ok { output := decoded, consumed := k' }, { z' with output := o' })) mem' F := by
  simp only [«core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>»,
    «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteSlice^core:prelude/bytes.wado/AsByteSlice::as_byte_slice»,
    pure_bind]
  rw [bind_ok _ _ _ _ _ _ (allow_ok _ _ _ mem F hl hm hmore)]
  dsimp only
  rw [bind_ok _ _ _ _ _ _ e, hl]

/-- One call of `update` on `input`, from a stream whose output holds `out`
from 0 within `mx`, lets the output grow by `more`, and leaves as `CallOut`
says once its loop leaves as `LoopOut` says, the spec's run writing on more
input what it writes on less, and more. -/
theorem update_of_loop {fmt : «core:deflate/Format»} {data input : ByteArray} {Q : Nat} {o : Output}
    {base mx L w T more F : Nat} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32} {out : ByteArray}
    {z : IS} {mem : Mem} (r : Array UInt8) (a0 : Nat) (hl : z.output.len = Int32.ofNat out.size)
    (hmx : out.size ≤ mx) (oq : Outq o .empty 0 mx w) (hw15 : w ≤ 2 ^ 15) (hmore : more < 2 ^ 31)
    (hrest : (Zlib.Result.state (run0 input)).out.size ≤ L)
    (hpx : ∀ x y, ∃ v, (Zlib.Result.state (run0 (x ++ y))).out = (Zlib.Result.state (run0 x)).out ++ v)
    (hroom : 2 * (base + 4 * T + 1024) + 8 * (min (allowed out.size more) L + 273) + 1024 < 2 ^ 32)
    (hb : 8 * (min (allowed out.size more) L + 273) ≤ base) (hFo : 2 ^ 31 < F)
    (hloop : ∃ res mem', Wado.loop ({ z with output := { z.output with max := Int32.ofNat (allowed out.size more) } },
        0, default)
        («core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>$loop_1»
          { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) }) mem F = .ok (res, mem') ∧
      LoopOut fmt data input Q { o with max := Int32.ofNat (allowed out.size more) } base 0 (allowed out.size more) w
        T .empty E run0 X t out default res mem') :
    ∃ res mem', «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (Int32.ofNat more) mem F =
        .ok (res, mem') ∧
      CallOut fmt data input Q { o with max := Int32.ofNat (allowed out.size more) } base (allowed out.size more) w T
        E run0 X t out res mem' := by
  have hmx29 : min (allowed out.size more) L + 273 < 2 ^ 29 := room_29 hroom
  have h30 : min (allowed out.size more) L < 2 ^ 30 := by omega
  have h30F : 2 ^ 30 < F := Nat.lt_trans (by decide) hFo
  have oq' := Outq.allow oq out.size more (by have := oq.hmx; omega)
  obtain ⟨⟨ex, z', k', ret'⟩, mem', e, hlo⟩ := hloop
  rw [update_eq r a0 hl (by have := oq.hmx; omega) hmore e]
  cases ex with
  | zero =>
    obtain ⟨-, hlo⟩ := hlo
    simp only [show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte]
    rcases hlo with ⟨hk', c', y, hM⟩ | ⟨j, pos, y, bytes', hj, hrun, hsmx', hdone, hout', Sp, C, kc, -, -, hO⟩
    · rw [ByteArray.extract_zero_size] at hM
      obtain ⟨bytes', h7, Sp, C, kc, -, -, h12⟩ := hM.outS
      have h10' := hM.bound
      rw [Nat.zero_add] at h7 h10'
      have h10 : (out ++ y).size ≤ min (allowed out.size more) L :=
        Nat.le_min.mpr ⟨h10', Nat.le_trans (by simpa only [ByteArray.append_empty] using hM.out_le .empty) hrest⟩
      obtain ⟨bytes'', mem'', run1, ek, hr1, hPk⟩ := Live.keep (F := F) hM oq' hw15 (keep_base hb h10)
      rw [h7, bind_ok _ _ _ _ _ _ (to_list_of_out h12 (Nat.lt_of_le_of_lt h10 h30) hFo)]
      rw [← h7, bind_ok _ _ _ _ _ _ ek]
      exact ⟨_, _, rfl, .inl ⟨c', y, run1, rfl, hk', fun more => hr1 more, hPk⟩⟩
    · rw [Nat.zero_add] at hout' hsmx'
      have hsmx : (out ++ y).size ≤ min (allowed out.size more) L := by
        obtain ⟨x, hx⟩ := hpx (input.extract 0 j) (input.extract j input.size)
        rw [extract_join input hj, ByteArray.extract_zero_size, hrun] at hx
        have := congrArg ByteArray.size hx
        simp only [Zlib.Result.state, ByteArray.size_append] at this hrest
        exact Nat.le_min.mpr ⟨hsmx', by rw [ByteArray.size_append]; omega⟩
      obtain ⟨mem'', ek, -⟩ := TranslatedInflateWindow.keep_window_ok (F := F) oq' hw15 hO
        (Nat.le_trans (keep_base hb hsmx) (by rw [Nat.add_assoc]; exact Nat.le_add_right _ _))
      rw [hout', bind_ok _ _ _ _ _ _ (to_list_of_out hO (Nat.lt_of_le_of_lt hsmx h30) hFo), bind_ok _ _ _ _ _ _ ek]
      exact ⟨_, _, rfl, .inr ⟨j, pos, y, hj, hrun, rfl, hdone⟩⟩
  | succ n =>
    cases n with
    | succ => exact hlo.elim
    | zero =>
      obtain ⟨j, er, y, bytes', hj, hr', hE, hf, -, -⟩ := hlo
      subst hr'
      exact ⟨_, _, rfl, j, hj, hE, hf⟩

/-- One call of `update` on `input`, from a stream paused on `data`
whose output starts at 0, lets the output grow by `more` and leaves as
`CallOut` says. -/
theorem update_ok {fmt : «core:deflate/Format»} {data input : ByteArray} {c Q : Nat} {o : Output}
    {base mx L w T more F : Nat} {E : List (Nat × Nat)} {run0 : Run} {X : ByteArray} {t : UInt32}
    {out : ByteArray} {z : IS} {mem : Mem} (r : Array UInt8) (a0 : Nat)
    (hd : ∀ j, j < input.size → r[a0 + j]! = input[j]!) (hb0 : a0 + input.size < 2 ^ 30)
    (hr : a0 + input.size ≤ r.size) (hT : stageMax ≤ T)
    (hT' : T < 2 ^ 30) (hP : Live fmt data c Q o base 0 mx w T .empty E run0 X t out z mem) (oq : Outq o .empty 0 mx w)
    (hw15 : w ≤ 2 ^ 15) (hmore : more < 2 ^ 31) (hrest : (Zlib.Result.state (run0 input)).out.size ≤ L)
    (hroom : 2 * (base + 4 * T + 1024) + 8 * (min (allowed out.size more) L + 273) + 1024 < 2 ^ 32)
    (hb : 8 * (min (allowed out.size more) L + 273) ≤ base)
    (hFd : 2 * ((data ++ input).size * 8 + 2 ^ 16) < F) (hFo : 2 ^ 31 < F) (hFn : input.size < F) :
    ∃ res mem', «core:deflate/core:deflate/InflateStream::update$unchecked<core:prelude/bytes.wado/ByteSlice>» z
        { repr := r, start := Int32.ofNat a0, «end» := Int32.ofNat (a0 + input.size) } (Int32.ofNat more) mem F =
        .ok (res, mem') ∧
      CallOut fmt data input Q { o with max := Int32.ofNat (allowed out.size more) } base (allowed out.size more) w T
        E run0 X t out res mem' := by
  obtain ⟨bytes, hout, -⟩ := hP.outS
  have hmx := hP.bound
  rw [Nat.zero_add] at hout hmx
  have hP' := Live.allow hP (Int32.ofNat (allowed out.size more)) (allowed out.size more)
    (by unfold allowed; have := oq.hmx; omega)
  refine update_of_loop r a0 (by rw [hout]; rfl) hmx oq hw15 hmore hrest hP.prefix hroom hb hFo ?_
  exact loop_ok (ret := default)
    (z := { z with output := { z.output with max := Int32.ofNat (allowed out.size more) } }) r a0 hd hb0 hr hT hT'
    (Nat.zero_le _) (Outq.allow oq out.size more (by have := oq.hmx; omega)) hrest
    (by rw [Nat.zero_add]; exact hroom) hFd hFo hFn mem (Mid.start hP')

end TranslatedInflateUpdate
