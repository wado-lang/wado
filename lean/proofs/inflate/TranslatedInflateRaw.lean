import TranslatedInflateZlib

/-!
# `decompress` of a raw DEFLATE stream

`decode_at` reads a raw stream with `inflate_raw_ex` alone, so `decompress`
returns what `Zlib.decompress .raw` does.
-/

open Wado Translated Zlib TranslatedInflateZlib TranslatedInflateBits TranslatedInflateCodes TranslatedAllocator
  TranslatedInflateBlocks TranslatedLinear

namespace TranslatedInflateRaw

/-- On an empty input `inflate_raw_ex` fails reading the first block's header,
once it has dropped the table block it took. -/
theorem raw_empty (input : Input) (o : Output) {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F : Nat)
    (hpi : input.block.ptr = Int32.ofNat 0) (h : Heap [] bins fr mem) (hF : 2 ^ 16 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) :
<<<<<<< HEAD
    ∃ e mem' bs' bins' fr', «core:deflate/inflate_raw_ex» input (Int32.ofNat 0) (Int32.ofNat 0) o mem F =
      .ok ((.Err e, { o with start := o.len }), mem') ∧ Heap bs' bins' fr' mem' := by
||||||| 3ff3fb7d3
    ∃ e mem' bs' bins' fr', «core:zlib/inflate_raw_ex» input (Int32.ofNat 0) (Int32.ofNat 0) o mem F =
      .ok ((.Err e, { o with start := o.len }), mem') ∧ Heap bs' bins' fr' mem' := by
=======
    ∃ e mem' bs' bins' fr', «core:zlib/inflate_raw_ex» input (Int32.ofNat 0) (Int32.ofNat 0) o mem F =
      .ok ((.Err e, { o with start := o.len }), mem') ∧ Heap bs' bins' fr' mem' ∧ mem'.blocks = [] := by
>>>>>>> origin/main
  obtain ⟨mem1, Q, bs1, bins1, fr1, hnew, hh1, -, hbl, -⟩ := TranslatedInflateNew.new_ok mem F (Int32.ofNat 0)
    (Int32.ofNat 0 + Int32.ofNat 0) h (by simp; omega) (by omega) hroom
  obtain ⟨mem2, bs2, bins2, hfree, hh2, hbl2, -⟩ :=
    realloc_free_ok mem1 F Q 5800 hh1 (by rw [hbl]; exact List.mem_cons_self) (Int32.ofNat 5800) 16
<<<<<<< HEAD
  refine ⟨.TruncatedDeflateData, mem2, bs2, bins2, fr1, ?_, hh2⟩
||||||| 3ff3fb7d3
  refine ⟨.InvalidDeflateData, mem2, bs2, bins2, fr1, ?_, hh2⟩
=======
  refine ⟨.InvalidDeflateData, mem2, bs2, bins2, fr1, ?_, hh2, by simp [hbl2, hbl, h.nil_blocks]⟩
>>>>>>> origin/main
  rw [raw_eq, bind_ok _ _ _ _ _ _ hnew]
  let st := TranslatedInflateNew.newState (Int32.ofNat 0) (Int32.ofNat 0 + Int32.ofNat 0) Q
  have hy := need_bits_checked_yields st .empty input 0 0 0 3 F hpi ⟨by decide, rfl, Nat.le_refl _, by decide⟩
    (by simp only [st, TranslatedInflateNew.newState, i32_add]; rfl) (by decide) (by omega) mem1
    ⟨Nat.zero_le _, by decide, fun k _ hk => absurd hk (Nat.not_lt_zero _)⟩
  rw [← show st = seek st .empty (0 * 8) 0 from newState_seek _ 0 _ Q] at hy
  have hdone : Runs F (rawBody input ({ o with start := o.len }, st, default))
      (.done 1 ({ o with start := o.len },
        { seek st .empty 0 0 with codes := { (default : «core:linear/LinearArray<i32>») with «$moved» := true } },
        .Err .TruncatedDeflateData)) (fun m => m = mem1) (fun m => m = mem2) := by
    rintro m rfl
    refine ⟨mem2, ?_, rfl⟩
    rw [raw_opens]
    simp only [«core:deflate/open_block», bind_assoc]
    rw [show (3 : Int32) = Int32.ofNat 3 from rfl, bind_ok _ _ _ _ _ _ hy]
    simp only [show ¬ (0 + 3 ≤ ByteArray.empty.size * 8) by decide, ↓reduceIte, pure_bind, opened, tailOf, seek_moved, seek_codes, st,
      TranslatedInflateNew.newState, codesAt_moved, Bool.not_false]
    simp only [«core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop», «core:linear/ALIGN»,
      TranslatedInflateNew.codesAt]
    simp only [bind, StateT.bind, ReaderT.bind, Except.bind, pure, StateT.pure, ReaderT.pure, Except.pure, hfree]
    rfl
  obtain ⟨_, hl, rfl⟩ := loop_runs _ (rawBody input) (fun _ => _) (fun _ m => m = mem1) (fun m => m = mem2) 0 F 1 _
    rfl (by omega) (fun _ h => absurd h (Nat.not_lt_zero _)) hdone mem1 rfl
  rw [bind_ok _ _ _ _ _ _ hl]
  simp only [show ((1 : Nat) == 1) = true from rfl, ↓reduceIte]
  rfl

/-! ## The spec's raw stream -/

theorem rawAt_run (data : ByteArray) :
    rawAt data 0 = match inflateRun data 0 with
      | .ok () st => .ok (st.out, (st.pos + 7) / 8)
      | .error e _ => .error e := by
  simp only [rawAt, inflateAt, bind, Except.bind, pure, Except.pure]
  rcases inflateRun data 0 with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> rfl

theorem rawAt_blocks (data : ByteArray) (r : ByteArray × Nat) (hz : rawAt data 0 = .ok r) :
    ∃ st, inflateRun data 0 = .ok () st ∧ st.out = r.1 := by
  rw [rawAt_run] at hz
  rcases hR : inflateRun data 0 with ⟨⟨⟩, st⟩ | ⟨err, st⟩
  · rw [hR] at hz; cases hz; exact ⟨st, rfl, rfl⟩
  · rw [hR] at hz; cases hz

/-- What decoding the raw DEFLATE stream at the start of `data` writes before
it ends or fails. -/
def rawPeak (data : ByteArray) : Nat := (inflateRun data 0).state.out.size

/-- A stream the spec accepts writes what it returns and no more. -/
theorem rawAt_peak (data : ByteArray) (r : ByteArray × Nat) (hz : rawAt data 0 = .ok r) : rawPeak data = r.1.size := by
  obtain ⟨st, hst, heq⟩ := rawAt_blocks data r hz
  rw [rawPeak, hst, ← heq]
  rfl

theorem decompress_raw (data : ByteArray) :
    Zlib.decompress .raw data = match rawAt data 0 with
      | .ok (out, t) => if t != data.size then .error .trailingData else .ok out
      | .error e => .error e := by
  simp only [Zlib.decompress, decodeAt, bind, Except.bind, show (Format.raw == Format.gzip) = false from rfl,
    Bool.false_eq_true, ↓reduceIte]
  rcases rawAt data 0 with e | ⟨out, t⟩
  · rfl
  · by_cases h : t = data.size
    · simp [h, pure, Except.pure]
    · simp [h, pure, Except.pure, throw, throwThe, MonadExceptOf.throw]

/-! ## The first stream -/

theorem raw_none (data : ByteArray) (h0 : data.size = 0) (r : ByteArray × Nat) : rawAt data 0 ≠ .ok r := by
  intro hz
  obtain ⟨e, st, he⟩ := blocks_short data 32768 (0 * 8) (data.size * 8) .empty (by omega)
  rw [rawAt_run, inflateRun, he] at hz
  cases hz

theorem lin_len (p n : Nat) : «core:linear/core:linear/LinearArray<u8>::len» (linAt p n) = pure (Int32.ofNat n) :=
  rfl

theorem raw_empty_fails (input : Bytes) (data : ByteArray) (mx F : Nat) (hF : 2 ^ 16 < F) :
    EmptyFails input data .Raw mx F := by
  intro _ m ⟨bins, fr, hh, hroom⟩
<<<<<<< HEAD
  obtain ⟨e, m', bs', bins', fr', he, hh'⟩ := raw_empty (linAt 0 0) (newOut (clampMax mx)) m F rfl hh hF hroom
  refine ⟨_, m', ?_, e, rfl, bs', bins', fr', hh'⟩
  simp only [«core:deflate/decode_at», lin_len, pure_bind]
||||||| 3ff3fb7d3
  obtain ⟨e, m', bs', bins', fr', he, hh'⟩ := raw_empty (linAt 0 0) (newOut (clampMax mx)) m F rfl hh hF hroom
  refine ⟨_, m', ?_, e, rfl, bs', bins', fr', hh'⟩
  simp only [«core:zlib/decode_at», lin_len, pure_bind]
=======
  obtain ⟨e, m', bs', bins', fr', he, hh', hbl⟩ := raw_empty (linAt 0 0) (newOut (clampMax mx)) m F rfl hh hF hroom
  refine ⟨_, m', ?_, e, rfl, ⟨bs', bins', fr', hh'⟩, hbl⟩
  simp only [«core:zlib/decode_at», lin_len, pure_bind]
>>>>>>> origin/main
  rw [show (0 : Int32) = Int32.ofNat 0 from rfl, i32_sub _ _ (Nat.le_refl _), bind_ok _ _ _ _ _ _ he]
  rfl

/-- `decode_at` decodes a raw stream as `rawAt` does. -/
theorem raw_first (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F K : Nat)
    (hF : 2 ^ 30 + data.size * 8 < F) :
    FirstReaches input data .Raw (rawAt data 0) mx F K (rawPeak data) (fun _ => True)
      (· = .None) := by
  intro E p fr _ hp32 hroom
  have h30 := hr.h30
  have hcm : clampMax mx + 273 < 2 ^ 31 := by unfold clampMax; omega
  -- `omega` exceeds the recursion depth on these two.
  have hF1 : 2 ^ 27 + 33 < F := Nat.lt_of_le_of_lt (show 2 ^ 27 + 33 ≤ 2 ^ 30 + data.size * 8 by omega) hF
  have hF2 : data.size * 8 + 2 ^ 16 < F := Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 30 + data.size * 8 by omega) hF
  have hroom' : fr + wide 5800 + 8 * (min (clampMax mx) (rawPeak data) + 273) + 1024 < 2 ^ 32 :=
    Nat.lt_of_le_of_lt (Nat.add_le_add_right (Nat.add_le_add_right (Nat.add_le_add_right
      (Nat.le_add_right fr K) _) _) _) hroom
  have hc : TranslatedInflateFast.CapOk (inflateRun data 0) 0 (rawPeak data) := by
    unfold TranslatedInflateFast.CapOk rawPeak; omega
  have hraw := raw_runs (E := E) (linAt p data.size) data p data.size 0 (newOut (clampMax mx)) (newOut (clampMax mx)).bytes
    fr (wide 5800) 0 (clampMax mx) (rawPeak data) 32768 F 0 .empty rfl rfl (Nat.le_refl _) hp32 (by omega)
    (Nat.zero_le _) rfl rfl ⟨rfl, Nat.le_refl _, rfl, rfl, by decide, hcm⟩ (Nat.zero_le _) rfl
    (Nat.lt_of_le_of_lt (by omega) hroom') hroom' hF1 hF2 hc
  simp only [«core:deflate/decode_at», lin_len, pure_bind]
  rw [show (0 : Int32) = Int32.ofNat 0 from rfl, i32_sub _ _ (Nat.zero_le _)]
  refine Reaches.bind (hraw.mono (fun _ h => ⟨h, .inl rfl⟩) (fun _ _ h => h)) ?_
  rintro ⟨r, o2⟩
  rcases r with k | e
  · rintro m ⟨pos, out, bytes, hR, hpos, hs, rfl, rfl, hO, -⟩
    refine ⟨_, m, rfl, out, (pos + 7) / 8, by rw [rawAt_run, inflateRun, hR],
      by rw [i32_add, Nat.sub_zero, Nat.zero_add], by omega, by omega,
      by simp only [TranslatedInflateGrow.outWith, Nat.zero_add], rfl, hO, trivial, rfl⟩
  · rintro m ⟨hE, bytes, out, rfl, hO⟩
    refine ⟨_, m, rfl, fun r hzr => ?_, rfl, out, hO⟩
    obtain ⟨st, hst, heq⟩ := rawAt_blocks data r hzr
    rw [inflateRun] at hst
    rw [hst] at hE
    obtain ⟨hlt, rfl⟩ := hE
    exact ⟨by rw [← heq]; simpa using hlt, rfl⟩

/-! ## `decompress` -/

/-- `decompress` of a raw DEFLATE stream, run from a fresh instance after
`init`, returns what `Zlib.decompress .raw` does, an output past `max` as
`OutputExceedsMax`, and an error where the spec errs, leaving no block in the
heap. -/
theorem decompress_raw_eq (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hmem : data.size + 8 * min mx (rawPeak data) + 2 ^ 16 < 2 ^ 32)
    (hF : 2 ^ 30 + data.size * 8 < F) :
<<<<<<< HEAD
    ∃ r mem', (init *> «core:deflate/core:deflate/decompress<&core:prelude/bytes.wado/ByteList>» input .Raw
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧
||||||| 3ff3fb7d3
    ∃ r mem', (init *> «core:zlib/core:zlib/decompress<&core:prelude/bytes.wado/ByteList>» input .Raw
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧
=======
    ∃ r mem', (init *> «core:zlib/core:zlib/decompress<&core:prelude/bytes.wado/ByteList>» input .Raw
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧ mem'.blocks = [] ∧
>>>>>>> origin/main
      match Zlib.decompress .raw data with
      | .ok out => r = if out.size ≤ mx then .Ok { repr := out.data, used := Int32.ofNat out.size }
          else .Err .OutputExceedsMax
      | .error _ => ∃ e, r = .Err e := by
  refine decompress_of input data hr .Raw (rawAt data 0) (rawAt data 0) _ mx F 0 (rawPeak data) hmx
    (Nat.zero_le _) hmem hF (decompress_raw data) (fun r hz => Nat.le_of_eq (rawAt_peak data r hz).symm)
    (raw_none data) (raw_empty_fails input data mx F (by omega)) _ (raw_first input data hr mx F 0 hF)
    (fun _ _ _ _ _ _ => cont_single rfl (by omega))

/-- `decode` of a raw DEFLATE stream, run from a fresh instance after `init`,
returns what `Zlib.decode .raw` does, as `Decodes` says, and no header. -/
theorem decode_raw_eq (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hmem : data.size + 8 * min mx (rawPeak data) + 2 ^ 16 < 2 ^ 32)
    (hF : 2 ^ 30 + data.size * 8 < F) :
    ∃ r mem', (init *> «core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>» input .Raw
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧ Decodes input data mx (· = .None) (Zlib.decode .raw data) r :=
  decode_of input data hr .Raw (rawAt data 0) _ mx F (rawPeak data) hmx hmem hF
    (decode_spec .raw data) (fun r hz => Nat.le_of_eq (rawAt_peak data r hz).symm)
    (raw_none data) (raw_empty_fails input data mx F (by omega)) _ (raw_first input data hr mx F 0 hF)

end TranslatedInflateRaw
