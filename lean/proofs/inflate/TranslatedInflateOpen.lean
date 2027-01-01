import TranslatedInflateUpdate
import TranslatedDecompress

/-!
# A raw stream `InflateStream::new` opens is paused before any input

`InflateStream::new` opens a raw stream paused on no input, the spec's run of
blocks yet to start, with no output and an empty heap block for the output.
-/

open Wado Translated Zlib TranslatedAllocator TranslatedLinear TranslatedInflateBits TranslatedInflateCodes
  TranslatedInflateBlocks TranslatedInflateGrow TranslatedInflateOutput TranslatedInflatePiece TranslatedInflateNew
  TranslatedInflateStream TranslatedDecompress

namespace TranslatedInflateOpen

/-- The output `InflateStream::new` opens with a window of `2 ^ wb` bytes. -/
def winOut (wb : Nat) : Output := { newOut (clampMax 0) with window := Int32.ofNat (2 ^ wb) }

theorem winOut_outq {wb : Nat} (h15 : wb ≤ 15) : Outq (winOut wb) .empty 0 0 (2 ^ wb) :=
  ⟨rfl, Nat.le_refl _, rfl, rfl, Nat.lt_of_le_of_lt (Nat.pow_le_pow_right (by decide) h15) (by decide), by decide⟩

/-- The stream `InflateStream::new` opens: as `decode_whole` opens one, but
keeping no gzip header. -/
def openStream (fmt : «core:deflate/Format») (Q : Nat) (o : Output) : IS :=
  { newStream fmt Q o with keeps_header := false }

theorem new_eq (fmt : «core:deflate/Format») (wb : Nat) (h8 : 8 ≤ wb)
    (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat} {fr : Nat}
    (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (Q : Nat) (mem' : Mem) {bs' : List Blk} {bins' : Nat → List Nat}
    {fr' : Nat} (h' : Heap bs' bins' fr' mem')
    (hn : «core:deflate/core:deflate/InflateState::new» (Int32.ofNat 0) (Int32.ofNat 0) mem F =
      .ok (newState (Int32.ofNat 0) (Int32.ofNat 0) Q, mem')) :
    «core:deflate/core:deflate/InflateStream::new» fmt (Int32.ofNat wb) mem F =
      .ok (openStream fmt Q (winOut wb), mem') := by
  have hc : (decide ((8 : Int32) ≤ Int32.ofNat wb) && decide (Int32.ofNat wb ≤ 15)) = true := by
    have h1 : (8 : Int32) ≤ Int32.ofNat wb := by
      rw [show (8 : Int32) = Int32.ofNat 8 from rfl, i32_le _ _ (by omega) (by omega)]; exact h8
    have h2 : Int32.ofNat wb ≤ 15 := by
      rw [show (15 : Int32) = Int32.ofNat 15 from rfl, i32_le _ _ (by omega) (by omega)]; exact h15
    simp only [decide_eq_true h1, decide_eq_true h2, Bool.and_self]
  have hw : (1 : Int32) <<< Int32.ofNat wb = Int32.ofNat (2 ^ wb) := by
    rw [show (1 : Int32) = Int32.ofNat 1 from rfl, i32_shl _ _ (by omega), Nat.one_mul]
  simp only [«core:deflate/core:deflate/InflateStream::new», «core:deflate/MAX_WINDOW_BITS», pure_bind, hc,
    Bool.not_true, Bool.false_eq_true, ↓reduceIte, «core:deflate/core:deflate/InflateStream::new$unchecked», hw]
  rw [show (0 : Int32) = Int32.ofNat 0 from rfl, bind_ok _ _ _ _ _ _ (new_returns 0 F (by decide) mem h)]
  simp only [«core:deflate/core:deflate/InflateStream::opened», Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    bind_pure]
  rw [show (0 : Int32) = Int32.ofNat 0 from rfl, bind_ok _ _ _ _ _ _ hn]
  have hfrom : «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/From<Array<u8>>::from»
      #[] mem' F = .ok ({ repr := #[], used := 0 }, mem') := rfl
  cases fmt <;> simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hfrom, show Int32.ofNat 0 = 0 from rfl,
    TranslatedLinear.empty_ok mem' F h'] <;> rfl

/-- `InflateStream::new` opens a stream with no output, its table block the one
block it adds to the heap. -/
theorem new_open (fmt : «core:deflate/Format») (wb : Nat) (h8 : 8 ≤ wb)
    (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat} {fr : Nat}
    (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hF2 : 5800 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) {E : List (Nat × Nat)} (hall : ∀ x ∈ mem.blocks, x ∈ E) :
    ∃ mem' Q fr', fr' ≤ fr + wide 5800 ∧
      «core:deflate/core:deflate/InflateStream::new» fmt (Int32.ofNat wb) mem F =
        .ok (openStream fmt Q (winOut wb), mem') ∧
      OutG fr' 0 .empty [(Q, 5800)] E (fun _ => True) (winOut wb).bytes .empty mem' := by
  obtain ⟨mem', Q, bs', bins', fr', hn, r1, r2, r3, -, -, -, -, -, -⟩ :=
    new_ok mem F (Int32.ofNat 0) (Int32.ofNat 0) h hF hF2 hroom
  have hQ3 : (Q, 5800) ∈ mem'.blocks := by rw [r3]; exact List.mem_cons_self
  have hbQ := r1.block hQ3
  refine ⟨mem', Q, fr', r2, new_eq fmt wb h8 h15 mem F h Q mem' r1 hn,
    0, 0, 0, rfl, rfl, Nat.le_refl _, rfl, by decide, .inl (Nat.zero_le _), rfl,
    ⟨Nat.zero_le _, Nat.zero_le _, Nat.zero_le _, trivial, Holds.empty (Nat.zero_le _) (Nat.zero_le _),
      Or.inr ⟨rfl, rfl⟩, fun x hx => ?_, fun x hx => ?_, bs', bins', fr', 0, r1, by omega, Or.inl ⟨rfl, rfl⟩⟩,
    Holds.empty (Nat.zero_le _) (Nat.zero_le _)⟩
  · rw [List.mem_singleton] at hx
    subst hx
    exact ⟨hQ3, by omega⟩
  · rw [r3, List.mem_cons] at hx
    rcases hx with rfl | hx
    · exact .inr (.inl (List.mem_singleton_self _))
    · exact .inr (.inr (hall x hx))

/-- `InflateStream::new` opens a raw stream paused on no input, the spec's
blocks yet to run, its table block the one block it adds to the heap. -/
theorem new_raw_ok (wb : Nat) (h8 : 8 ≤ wb) (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat} {fr T : Nat}
    (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hF2 : 5800 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) (hT : T < 2 ^ 30) {E : List (Nat × Nat)} (hall : ∀ x ∈ mem.blocks, x ∈ E) :
    ∃ mem' Q fr', fr' ≤ fr + wide 5800 ∧
      «core:deflate/core:deflate/InflateStream::new» .Raw (Int32.ofNat wb) mem F =
        .ok (newStream .Raw Q (winOut wb), mem') ∧
      Paused .Raw .empty 0 Q (winOut wb) fr' 0 0 (2 ^ wb) T .empty E
        (fun more => Zlib.Resume.rest ⟨more, 2 ^ wb⟩ ⟨0, .empty⟩) .empty 0 .empty (newStream .Raw Q (winOut wb))
        mem' := by
  obtain ⟨mem', Q, fr', r2, e, hO⟩ := new_open .Raw wb h8 h15 mem F h hF hF2 hroom hall
  refine ⟨mem', Q, fr', r2, e, 0, (winOut wb).bytes, Nat.le_refl _,
    Nat.le_refl _, rfl, ⟨by simp [newStream], by simp, by simp⟩, rfl, rfl, rfl, rfl, rfl, Nat.le_refl _,
    ⟨0, 0, Zlib.Resume.rest, rfl, ⟨rfl, rfl, rfl, ⟨⟨_, rfl, by simp⟩, ⟨_, rfl, by simp⟩⟩⟩,
      (fun h => by cases h), by simp [FitsIn], Nat.le_refl _, by decide, rfl,
      fun more => by rw [ByteArray.empty_append]⟩,
    Nat.zero_le _, OutS.empty hT hO, fun st h => by simp [Zlib.Resume.rest_run, bit] at h,
    .inr ⟨rfl, rfl, rfl, rfl, rfl⟩⟩

/-- `InflateStream::new` opens a zlib stream paused before its header on no
input, allowing a window of `2 ^ wb` bytes, its table block the one block it
adds to the heap. -/
theorem new_zlib_ok (wb : Nat) (h8 : 8 ≤ wb) (h15 : wb ≤ 15) {bs : List Blk} {bins : Nat → List Nat} {fr T : Nat}
    (mem : Mem) (F : Nat) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hF2 : 5800 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) (hT : T < 2 ^ 30) {E : List (Nat × Nat)} (hall : ∀ x ∈ mem.blocks, x ∈ E) :
    ∃ mem' Q fr', fr' ≤ fr + wide 5800 ∧
      «core:deflate/core:deflate/InflateStream::new» .Zlib (Int32.ofNat wb) mem F =
        .ok (newStream .Zlib Q (winOut wb), mem') ∧
      PausedH .empty Q (winOut wb) fr' T (2 ^ wb) E (newStream .Zlib Q (winOut wb)) mem' := by
  obtain ⟨mem', Q, fr', r2, e, hO⟩ := new_open .Zlib wb h8 h15 mem F h hF hF2 hroom hall
  refine ⟨mem', Q, fr', r2, e, (winOut wb).bytes, by decide, ⟨by simp [newStream], by simp, by simp⟩, rfl, rfl, rfl,
    Nat.pow_le_pow_right (by decide) h15, rfl, rfl, rfl, rfl, ⟨rfl, rfl, rfl, ⟨⟨_, rfl, by simp⟩, ⟨_, rfl, by simp⟩⟩⟩,
    rfl, rfl, rfl, OutS.empty hT hO, .inr rfl⟩

end TranslatedInflateOpen
