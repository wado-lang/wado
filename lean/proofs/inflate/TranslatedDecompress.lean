import TranslatedInflateGzip
import TranslatedInit

/-!
# `decompress` and `decode` return what the spec does

`decompress` and `decode` copy the input to linear memory, open a stream with
`InflateStream::whole`, and run `decode_whole` from the input's start; for gzip
`decompress` runs it again on each member after the first. Each returns what
`Zlib.decompress` and `Zlib.decode` do. From a fresh instance it leaves no
block in the heap, and from any other heap no block but those it held.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes TranslatedAllocator TranslatedInflateReserve
  TranslatedInflateGrow TranslatedInflateBlocks TranslatedInflateCopy TranslatedLinear TranslatedInit
  TranslatedInflateFast TranslatedInflateNew TranslatedInflateStream TranslatedInflateGzip

namespace TranslatedDecompress

/-! ## The input and the output -/

/-- The output `Output::new` makes: no block yet, and `max` as given. -/
def newOut (mx : Nat) : Output :=
  { bytes := { block := { ptr := 0, bytes := 0 }, len := 0 }, start := 0, len := 0, max := Int32.ofNat mx,
    window := 32768 }

/-- The `max` `Output::new` keeps: room for a symbol past it under `i32::MAX`. -/
def clampMax (mx : Nat) : Nat := min mx (2147483647 - (258 + 15))

theorem new_yields {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mx F : Nat) (hmx : mx < 2 ^ 31) :
    Yields F («core:deflate/core:deflate/Output::new» (Int32.ofNat mx)) (newOut (clampMax mx)) (Heap bs bins fr) := by
  intro mem h
  have hdiv : (WDiv.div (Int32.ofNat 2147483647) (Int32.ofNat 1) : M Int32) = pure (Int32.ofNat 2147483647) := rfl
  have hmin : «core:prelude/numeric.wado/i32::min» (Int32.ofNat mx) (Int32.ofNat (2147483647 - (258 + 15))) =
      pure (Int32.ofNat (clampMax mx)) := by
    simp (disch := omega) only [«core:prelude/numeric.wado/i32::min», i32_lt, clampMax]
    by_cases hm : mx < 2147483647 - (258 + 15)
    · simp only [hm, decide_true, Builtin.select, ↓reduceIte, Nat.min_eq_left (Nat.le_of_lt hm)]
    · simp only [hm, decide_false, Builtin.select, Bool.false_eq_true, ↓reduceIte,
        Nat.min_eq_right (Nat.le_of_not_lt hm)]
  have hr : Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat 0) (Int32.ofNat 0) (Int32.ofNat 16)
      (Int32.ofNat 0) mem F = .ok (Int32.ofNat 0, mem) := realloc_null_ok mem F h _ _
  simp (disch := omega) only [«core:deflate/core:deflate/Output::new», «core:deflate/core:deflate/Output::new$unchecked»,
    «core:deflate/SYMBOL_ROOM», «core:deflate/WINDOW»,
    «core:linear/core:linear/LinearArray<u8>::filled», «core:linear/core:linear/LinearArray<u8>::filled$unchecked»,
    «core:linear/core:linear/LinearArray<u8>::unwritten$unchecked», «core:linear/ALIGN», Builtin.size_of,
    show Bits.width UInt8 = 1 from rfl, hdiv, i32_lit, i32_le, i32_sub, i32_add, i32_mul,
    GE.ge, Nat.zero_le, decide_true, Bool.true_and, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind,
    bind_assoc, Nat.zero_mul, beq_self_eq_true, hmin]
  simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hr, pure, StateT.pure, ReaderT.pure, Except.pure]
  rfl

/-- The slice `as_byte_slice` makes of a list. -/
def sliceOf (input : Bytes) : «core:prelude/slice.wado/Slice<u8>» := { repr := input.repr, start := 0, «end» := input.used }

theorem input_slice (input : Bytes) :
    «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList^core:prelude/bytes.wado/AsByteSlice::as_byte_slice»
      input = pure (sliceOf input) := rfl

/-- `of_bytes` copies the input into the block `realloc` hands out. -/
theorem of_bytes_ok (input : Bytes) (data : ByteArray) (hu : input.used = Int32.ofNat data.size)
    (hd : ∀ k, k < data.size → input.repr[k]! = data[k]!) (hsz : data.size ≤ input.repr.size)
    (h30 : data.size < 2 ^ 30) (mem mem1 : Mem) (p F : Nat)
    (hR : Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat 0) (Int32.ofNat 0) (Int32.ofNat 16)
      (Int32.ofNat data.size) mem F = .ok (Wado.cast (UInt32.ofNat p), mem1))
    (hp : p + data.size < 2 ^ 32) (hb : p + data.size ≤ mem1.bytes.size) (hw : p + data.size ≤ mem1.written.size)
    (hF : data.size < F) :
    ∃ mem2, «core:linear/core:linear/LinearArray<u8>::of_bytes<core:prelude/bytes.wado/ByteSlice>» (sliceOf input)
        (Int32.ofNat 0) (Int32.ofNat data.size) (Int32.ofNat 0) mem F =
        .ok (linAt p data.size, mem2) ∧ Copied p data data.size data.size mem1 mem2 := by
  obtain ⟨mem2, h2, hc⟩ := to_memory_runs input.repr data 0 p F mem1 (by simpa using hd) (by omega) (by omega) hp hF
    mem1 ⟨⟨by omega, by omega, fun k _ hk => absurd hk (Nat.not_lt_zero _)⟩, ⟨rfl, rfl, rfl, rfl, rfl, fun _ _ => ⟨rfl, rfl⟩⟩,
      hb, hw⟩
  have hfill : Builtin.memory_fill (Int32.ofNat (p + data.size)) 0 (Int32.ofNat 0) mem2 F = .ok ((), mem2) :=
    Builtin.memory_fill_none (Int32.ofNat (p + data.size)) 0 mem2 F (by
      rw [address_ofNat (by omega)]; have := hc.2.1.1; omega)
  refine ⟨mem2, ?_, hc⟩
  simp (disch := omega) only [«core:linear/core:linear/LinearArray<u8>::of_bytes<core:prelude/bytes.wado/ByteSlice>»,
    «core:linear/core:linear/LinearArray<u8>::of_bytes$unchecked<core:prelude/bytes.wado/ByteSlice>»,
    «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteSlice^core:prelude/bytes.wado/AsByteSlice::as_byte_slice»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_repr»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_start»,
    «core:linear/core:linear/LinearArray<u8>::unwritten$unchecked», «core:linear/ALIGN», Builtin.size_of,
    show Bits.width UInt8 = 1 from rfl, sliceOf, hu, i32_lit, i32_le, i32_sub, i32_add, i32_mul, Nat.zero_le,
    Nat.sub_zero, Nat.add_zero, Nat.mul_one, decide_true, Bool.true_and, Bool.and_self,
    Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind, bind_assoc, Nat.le_refl]
  simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hR]
  simp only [cast_u32_i32, i32_add] at h2 ⊢
  simp only [h2, hfill, pure, StateT.pure, ReaderT.pure, Except.pure]

theorem sliceOf_len {input : Bytes} {data : ByteArray} (hr : Rep input data) :
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len» (sliceOf input) =
      pure (Int32.ofNat data.size) := by
  rw [sliceOf, hr.hu]
  exact TranslatedStep.slice_len _ 0 _ (Nat.zero_le _) (by have := hr.h30; omega)

theorem clamp_eq (v lo hi : Nat) (hv : v < 2 ^ 31) (hl : lo ≤ hi) (hh : hi < 2 ^ 31) :
    «core:prelude/numeric.wado/i32::clamp» (Int32.ofNat v) (Int32.ofNat lo) (Int32.ofNat hi) =
      pure (Int32.ofNat (min (max v lo) hi)) := by
  have hl' : (Int32.ofNat lo ≤ Int32.ofNat hi) = True := by rw [i32_le _ _ (by omega) hh]; simp [hl]
  simp only [«core:prelude/numeric.wado/i32::clamp», «core:prelude/numeric.wado/i32::clamp$unchecked»,
    «core:prelude/numeric.wado/i32::min», «core:prelude/numeric.wado/i32::max», Builtin.select, hl',
    decide_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind, GT.gt, i32_lt lo v (by omega) hv]
  by_cases h1 : lo < v
  · simp only [h1, decide_true, ↓reduceIte, i32_lt v hi hv hh]
    by_cases h2 : v < hi
    · simp only [h2, decide_true, ↓reduceIte]; congr 2; omega
    · simp only [h2, decide_false, Bool.false_eq_true, ↓reduceIte]; congr 2; omega
  · simp only [h1, decide_false, Bool.false_eq_true, ↓reduceIte, i32_lt lo hi (by omega) hh]
    by_cases h2 : lo < hi
    · simp only [h2, decide_true, ↓reduceIte]; congr 2; omega
    · simp only [h2, decide_false, Bool.false_eq_true, ↓reduceIte]; congr 2; omega

/-- The input from byte `t` on, as a view. -/
theorem slice_rest {input : Bytes} {data : ByteArray} (hr : Rep input data) (t : Nat) (ht : t ≤ data.size) :
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::slice» (sliceOf input) (Int32.ofNat t)
      (Int32.ofNat data.size) = pure { repr := input.repr, start := Int32.ofNat t, «end» := input.used } := by
  have := hr.h30
  simp only [«core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::slice», sliceOf, hr.hu, Int32.sub_zero]
  rw [show (0 : Int32) = Int32.ofNat 0 from rfl, clamp_eq t 0 data.size (by omega) (Nat.zero_le _) (by omega),
    pure_bind, show min (max t 0) data.size = t by omega,
    clamp_eq data.size t data.size (by omega) ht (by omega), pure_bind,
    show min (max data.size t) data.size = data.size by omega, i32_add, i32_add, Nat.zero_add, Nat.zero_add]

theorem sliceOf_at {input : Bytes} {data : ByteArray} (hr : Rep input data) (k : Nat) (hk : k < data.size) :
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/Index<i32>::index»
      (sliceOf input) (Int32.ofNat k) = pure data[k]! := by
  have h30 := hr.h30
  have hsz := hr.hsz
  have := TranslatedStep.slice_at input.repr 0 data.size k (by omega) hsz (by omega)
  rw [Nat.zero_add] at this
  rw [sliceOf, hr.hu, ← hr.hd k hk]
  exact this

/-- `Output::to_list` copies the output out of its block. -/
theorem to_list_ok {base : Nat} {S : List (Nat × Nat)} {Fr : Mem → Prop} (o : Output) (out : ByteArray) (mem : Mem)
    (F : Nat) (hol : o.len = Int32.ofNat out.size) (hsz : out.size < 2 ^ 30) (hF : out.size < F)
    (hO : OutG base 0 .empty S E Fr o.bytes out mem) :
    «core:deflate/core:deflate/Output::to_list» o mem F = .ok ({ repr := out.data, used := Int32.ofNat out.size }, mem) := by
  obtain ⟨P, B, cap, hb1, hb2, hb3, hb4, hb5, -, -, -, hhold⟩ := hO
  have hassert : (decide ((0 : Int32) ≤ Int32.ofNat out.size) &&
      decide (Int32.ofNat out.size ≤ Int32.ofNat cap)) = true := by
    simp only [Bool.and_eq_true, decide_eq_true_eq]
    rw [show (0 : Int32) = Int32.ofNat 0 from rfl, i32_le _ _ (by omega) (by omega), i32_le _ _ (by omega) (by omega)]
    omega
  simp only [«core:deflate/core:deflate/Output::to_list», «core:linear/core:linear/LinearArray<u8>::to_byte_list»,
    «core:linear/core:linear/LinearArray<u8>::len», «core:linear/core:linear/LinearArray<u8>::to_byte_list$unchecked»,
    hol, hb2, hb1, hassert, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind]
  exact to_list_yields out P F hsz hF mem (by simpa using hhold)

/-! ## The stream -/

/-- The header `GzipHeader::new` makes. -/
def newHeader : «core:deflate/GzipHeader» :=
  { text := false, time := 0, os := 255, extra := { repr := #[], used := 0 }, name := ⟨"".toUTF8.data, 0⟩,
    comment := ⟨"".toUTF8.data, 0⟩, hcrc := false }

/-- The stream `InflateStream::whole` opens over the output `o`, its table
block at `Q`. -/
def newStream (fmt : Fmt) (Q : Nat) (o : Output) : IS :=
  { format := fmt, window := o.window, state := newState 0 0 Q, output := o, unread := { repr := #[], used := 0 },
    part := if fmt == .Raw then .Body else .Header, last_block := false, block := .None,
    checksum := initChk fmt, total := 0, failed := false, keeps_header := fmt == .Gzip, header := newHeader }

/-- `InflateStream::whole` makes the output, then the state, whose table block
it takes from the heap. -/
theorem whole_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (fmt : Fmt) (mx : Nat) (mem : Mem) (F : Nat)
    (hmx : mx < 2 ^ 31) (h : Heap bs bins fr mem) (hF : bs.length + 33 < F) (hF2 : 5800 < F)
    (hroom : fr + wide 5800 < 2 ^ 32) :
    ∃ mem' Q bs' bins' fr', «core:deflate/core:deflate/InflateStream::whole» fmt (Int32.ofNat mx) mem F =
        .ok (newStream fmt Q (newOut (clampMax mx)), mem') ∧
      Heap bs' bins' fr' mem' ∧ fr' ≤ fr + wide 5800 ∧ mem'.blocks = (Q, 5800) :: mem.blocks ∧
      mem.bytes.size ≤ mem'.bytes.size ∧ (∀ q m, (q, m) ∈ mem.blocks → q + m ≤ Q ∨ Q + 5800 ≤ q) ∧
      KeepsOthers mem mem' Q := by
  obtain ⟨mem', Q, bs', bins', fr', hn, r1, r2, r3, r4, r5, -, -, r8, -⟩ :=
    new_ok mem F (Int32.ofNat 0) (Int32.ofNat 0) h hF hF2 hroom
  refine ⟨mem', Q, bs', bins', fr', ?_, r1, r2, r3, r4, r5, r8⟩
  simp only [«core:deflate/core:deflate/InflateStream::whole», «core:deflate/core:deflate/InflateStream::opened»]
  rw [bind_ok _ _ _ _ _ _ (new_yields mx F hmx mem h), show (0 : Int32) = Int32.ofNat 0 from rfl, bind_ok _ _ _ _ _ _ hn]
  cases fmt <;> rfl

/-! ## Where the spec's stream ends -/

theorem run_pos {data : ByteArray} {t w : Nat} {st} (h : inflateRun data t w = .ok () st) : t * 8 ≤ st.pos :=
  (Fuel.inflateAt_fuel data t w).2 st.out st.pos (by simp [inflateAt, h])

theorem u32be_end {data : ByteArray} {q : Nat} {v : UInt32} (h : u32be data q = .ok v) : q + 4 ≤ data.size :=
  Nat.le_of_not_lt fun hl => u32be_short data q hl v h

theorem u32le_end {data : ByteArray} {q : Nat} {v : UInt32} (h : u32le data q = .ok v) : q + 4 ≤ data.size :=
  Nat.le_of_not_lt fun hl => u32le_short data q hl v h

theorem zlibAt_bounds {data : ByteArray} {t : Nat} {out : ByteArray} {t' : Nat} (h : zlibAt data t = .ok (out, t')) :
    t + 6 ≤ t' ∧ t' ≤ data.size := by
  by_cases h2 : t + 2 ≤ data.size
  · by_cases hh : HdrOk data[t]!.toNat data[t + 1]!.toNat
    · rw [zlibAt_run data t h2 hh] at h
      rcases hR : inflateRun data (t + 2) (2 ^ (data[t]!.toNat / 16 + 8)) with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;>
        simp only [hR, reduceCtorEq] at h
      have hp := run_pos hR
      simp only [bind, Except.bind] at h
      rcases hu : u32be data ((st.pos + 7) / 8) with e | v <;> simp only [hu, reduceCtorEq] at h
      have h4 := u32be_end hu
      split at h
      · cases h
      · cases h
        omega
    · exact absurd h (zlibAt_bad data t h2 hh _)
  · simp only [zlibAt, byteAt] at h
    by_cases h0 : t < data.size <;> simp [h0, show ¬ t + 1 < data.size by omega, bind, Except.bind] at h

theorem skip_go_gt (data : ByteArray) : ∀ fuel i j, skipZeroTerminated.go data i fuel = .ok j → i < j
  | 0, _, _, h => by simp [skipZeroTerminated.go] at h
  | f + 1, i, j, h => by
    simp only [skipZeroTerminated.go, bind, Except.bind] at h
    rcases hb : byteAt data i "unterminated string" with e | b <;> simp only [hb, reduceCtorEq] at h
    split at h
    · cases h
      omega
    · have := skip_go_gt data f (i + 1) j h
      omega

theorem extraField_ge {data : ByteArray} {on : Bool} {i j : Nat} {x : Option ByteArray}
    (h : extraField data on i = .ok (x, j)) : i ≤ j := by
  cases on
  · cases h
    omega
  · simp only [extraField, ↓reduceIte, bind, Except.bind] at h
    rcases h1 : byteAt data i "extra field" with e | a <;> simp only [h1, reduceCtorEq] at h
    rcases h2 : byteAt data (i + 1) "extra field" with e | b <;> simp only [h2, reduceCtorEq] at h
    cases h
    omega

theorem zeroTerminated_ge {data : ByteArray} {on : Bool} {i j : Nat} {x : Option ByteArray}
    (h : zeroTerminated data on i = .ok (x, j)) : i ≤ j := by
  cases on
  · cases h
    omega
  · simp only [zeroTerminated, ↓reduceIte, bind, Except.bind] at h
    rcases h1 : skipZeroTerminated data i with e | k <;> simp only [h1, reduceCtorEq] at h
    cases h
    have := skip_go_gt data _ i _ h1
    omega

theorem gzipHeader_end {data : ByteArray} {t i : Nat} {hd : GzipHeader} (h : gzipHeader data t = .ok (hd, i)) :
    t + 10 ≤ i := by
  simp only [gzipHeader, bind, Except.bind] at h
  rcases h1 : gzipFlags data t with e | flg <;> simp only [h1, reduceCtorEq] at h
  rcases h2 : extraField data (flg &&& 4 != 0) (t + 10) with e | ⟨x, j⟩ <;> simp only [h2, reduceCtorEq] at h
  rcases h3 : zeroTerminated data (flg &&& 8 != 0) j with e | ⟨y, k⟩ <;> simp only [h3, reduceCtorEq] at h
  rcases h4 : zeroTerminated data (flg &&& 16 != 0) k with e | ⟨c, l⟩ <;> simp only [h4, reduceCtorEq] at h
  have := extraField_ge h2
  have := zeroTerminated_ge h3
  have := zeroTerminated_ge h4
  cases h
  split <;> omega

theorem gzipAt_bounds {data : ByteArray} {t : Nat} {out : ByteArray} {t' : Nat} (h : gzipAt data t = .ok (out, t')) :
    t + 10 ≤ t' ∧ t' ≤ data.size := by
  rcases hh : gzipHeader data t with e | ⟨hd, i⟩
  · simp [gzipAt, gzipHeaderEnd_eq, hh, bind, Except.bind] at h
  have hi10 := gzipHeader_end hh
  by_cases hi : i ≤ data.size
  · rw [gzipAt_run data t hh hi] at h
    rcases hR : inflateRun data i with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> simp only [hR, reduceCtorEq] at h
    have hp := run_pos hR
    simp only [bind, Except.bind] at h
    rcases hu : u32le data ((st.pos + 7) / 8) with e | v <;> simp only [hu, reduceCtorEq] at h
    split at h
    · cases h
    rcases hu' : u32le data ((st.pos + 7) / 8 + 4) with e | v' <;> simp only [hu', reduceCtorEq] at h
    have h8 := u32le_end hu'
    split at h
    · cases h
    · cases h
      omega
  · exact absurd h (gzipAt_past data t (fun hd' i' h' => by rw [hh] at h'; cases h'; omega) _)

/-- A stream the spec reads takes at least what `decode_whole` asks of the
input before it starts. -/
theorem decodeAt_least {fmt : Fmt} {data : ByteArray} {t : Nat} {out : ByteArray} {t' : Nat}
    (h : decodeAt (specFmt fmt) data t = .ok (out, t')) : t + least fmt ≤ t' := by
  cases fmt with
  | Raw =>
    simp only [specFmt, decodeAt, rawAt, bind, Except.bind] at h
    rcases hR : inflateAt data t 32768 with e | ⟨o', pos⟩ <;> simp only [hR, reduceCtorEq] at h
    cases h
    have := (Fuel.inflateAt_fuel data t 32768).2 _ _ hR
    simp only [least]
    omega
  | Zlib => exact (zlibAt_bounds h).1
  | Gzip => exact (gzipAt_bounds h).1

/-- The spec reads no member from an input shorter than the least it takes. -/
theorem decodeAt_short {fmt : Fmt} {data : ByteArray} {t : Nat} (ht : t ≤ data.size)
    (hsh : data.size < t + least fmt) (r) : decodeAt (specFmt fmt) data t ≠ .ok r := by
  cases fmt <;> simp only [least] at hsh
  · omega
  · exact fun hr => by have := zlibAt_bounds hr; omega
  · exact fun hr => by have := gzipAt_bounds hr; omega

/-- The spec reads no raw stream from an empty input. -/
theorem raw_none {data : ByteArray} (h0 : data.size = 0) (r) : decodeAt (specFmt .Raw) data 0 ≠ .ok r := by
  intro hz
  obtain ⟨e, st, he⟩ := blocks_short data 32768 (0 * 8) (data.size * 8) .empty (by omega)
  simp only [specFmt, decodeAt, rawAt, inflateAt, inflateRun, he, bind, Except.bind, reduceCtorEq] at hz

/-! ## `decode_whole` from a fresh stream -/

/-- On an input shorter than the least a member takes from `t`, `decode_whole`
fails and changes nothing. -/
theorem decode_whole_short (z : IS) (input : Input) {data : ByteArray} {t : Nat} (mem : Mem) (F : Nat)
    (hl : input.len = Int32.ofNat data.size) (ht : t ≤ data.size) (hds : data.size < 2 ^ 31)
    (hs : data.size < t + least z.format) :
    «core:deflate/core:deflate/InflateStream::decode_whole» z input (Int32.ofNat t) mem F =
      .ok ((.Err .DataTooShort, z), mem) := by
  simp only [«core:deflate/core:deflate/InflateStream::decode_whole»,
    «core:linear/core:linear/LinearArray<u8>::len», hl, pure_bind, i32_sub _ _ ht]
  have h31 : data.size - t < 2 ^ 31 := by omega
  split <;> rename_i hf <;> simp only [least, hf] at hs
  · omega
  · rw [show (6 : Int32) = Int32.ofNat 6 from rfl]
    simp only [i32_lt _ _ h31 (show 6 < 2 ^ 31 by decide), show data.size - t < 6 by omega, decide_true,
      ↓reduceIte]
    rfl
  · rw [show (10 : Int32) = Int32.ofNat 10 from rfl]
    simp only [i32_lt _ _ h31 (show 10 < 2 ^ 31 by decide), show data.size - t < 10 by omega, decide_true,
      ↓reduceIte]
    rfl

/-- `decode_whole` sets where the state reads from and to before it reads, so
where the state ended before does not matter. -/
theorem decode_whole_end (z : IS) (input : Input) {data : ByteArray} {t : Nat} (e : Int32)
    (hl : input.len = Int32.ofNat data.size) (ht : t + least z.format ≤ data.size) (hds : data.size < 2 ^ 31) :
    «core:deflate/core:deflate/InflateStream::decode_whole» { z with state := { z.state with «end» := e } } input
      (Int32.ofNat t) = «core:deflate/core:deflate/InflateStream::decode_whole» z input (Int32.ofNat t) := by
  simp only [«core:deflate/core:deflate/InflateStream::decode_whole»,
    «core:linear/core:linear/LinearArray<u8>::len», hl, pure_bind, i32_sub _ _ (show t ≤ data.size by omega)]
  have h31 : data.size - t < 2 ^ 31 := by omega
  split <;> rename_i hf <;> simp only [least, hf] at ht
  all_goals first
    | (rw [show (0 : Int32) = Int32.ofNat 0 from rfl]
       simp only [i32_lt _ _ h31 (show 0 < 2 ^ 31 by decide), show ¬ data.size - t < 0 by omega, decide_false,
         Bool.false_eq_true, ↓reduceIte])
    | (rw [show (6 : Int32) = Int32.ofNat 6 from rfl]
       simp only [i32_lt _ _ h31 (show 6 < 2 ^ 31 by decide), show ¬ data.size - t < 6 by omega, decide_false,
         Bool.false_eq_true, ↓reduceIte])
    | (rw [show (10 : Int32) = Int32.ofNat 10 from rfl]
       simp only [i32_lt _ _ h31 (show 10 < 2 ^ 31 by decide), show ¬ data.size - t < 10 by omega, decide_false,
         Bool.false_eq_true, ↓reduceIte])

/-- What the spec's blocks write before they end or fail, for the member of the
format at `t`: from where its header ends, and nothing past a gzip header the
spec refuses. -/
def runPeak : Fmt → ByteArray → Nat → Nat
  | .Raw, data, t => (inflateRun data t).state.out.size
  | .Zlib, data, t => (inflateRun data (t + 2) (2 ^ (data[t]!.toNat / 16 + 8))).state.out.size
  | .Gzip, data, t => match gzipHeader data t with
    | .ok (_, i) => (inflateRun data i).state.out.size
    | .error _ => 0

/-- What `decode_whole` says of the header a member leaves: for gzip that it
agrees with the spec's, where the stream keeps one (`keeps`), starting from
`h0`. -/
def HdOf : Fmt → ByteArray → Nat → Bool → «core:deflate/GzipHeader» → «core:deflate/GzipHeader» → Prop
  | .Gzip, data, t, keeps, h0 => fun w => ∀ h i, gzipHeader data t = .ok (h, i) → HdrW keeps h0 w h
  | .Raw, _, _, _, _ => fun _ => True
  | .Zlib, _, _, _, _ => fun _ => True

/-- The part a member of the format starts in. -/
def firstPart (fmt : Fmt) : Part := if fmt == .Raw then .Body else .Header

/-- `decode_whole` decodes the member of any format at `t` as the spec does,
or fails where the spec does or passes `max`. -/
theorem member_reaches {input : Input} {data : ByteArray} {Pi mi Q : Nat} {o : Output} {base s mx Lc F : Nat}
    {pre : ByteArray} {E : List (Nat × Nat)} {fmt : Fmt}
    (L : Loop input data Pi mi Q o base s mx Lc 32768 F pre) {t : Nat} (hLc : s + runPeak fmt data t ≤ Lc)
    {z : IS} {bytes : Arr} {st : St} (fr : Fresh data Q fmt z o bytes s st) (hpart : z.part = firstPart fmt)
    (hw0 : z.keeps_header = true → z.header.extra.used = 0 ∧ z.header.name.used = 0 ∧ z.header.comment.used = 0)
    (ht : t ≤ data.size) (h31 : data.size < 2 ^ 31) (hds : fmt = .Gzip → 4 * data.size + 8 < 2 ^ 30)
    (hs : s ≤ mx) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_whole» z input (Int32.ofNat t))
      (OutG base s pre (blks Pi mi Q) E (Kept data Pi Q st) bytes .empty)
      (WDone fmt data t Pi mi Q z o base s mx pre E (HdOf fmt data t z.keeps_header z.header)) := by
  by_cases hsh : data.size < t + least fmt
  · intro mem hO
    refine ⟨_, mem, decode_whole_short z input mem F L.hil ht h31 (by rw [fr.hfmt]; exact hsh), ?_⟩
    refine ⟨fun r hr => absurd hr (decodeAt_short ht hsh r), z.state, bytes, .empty, o.window, z.block,
      z.last_block, z.part, z.checksum, z.total, z.header, ?_, fr.hst ▸ fr.hB.hc, fr.hst ▸ fr.hB.hm,
      OutG.imp hO And.left⟩
    have ho : z.output = outWith (withWin o o.window) bytes (s + ByteArray.empty.size) := by
      rw [fr.hout, ByteArray.size_empty, Nat.add_zero]; rfl
    rw [← ho]
  cases fmt with
  | Raw =>
    exact decode_whole_raw L (by simpa [CapOk, runPeak] using hLc) fr hpart ht h31 hs hFo
  | Zlib =>
    exact decode_whole_zlib L (by simpa [CapOk, runPeak] using hLc) fr hpart (by simp [least] at hsh; omega)
      h31 hs hFo
  | Gzip =>
    exact decode_whole_gzip L (fun h i hh => by simpa [CapOk, runPeak, hh] using hLc) fr hpart hw0
      (by simp [least] at hsh; omega) (hds rfl) hs hFo

/-- A member the spec decodes writes no more than its output. -/
theorem decodeAt_peak {fmt : Fmt} {data : ByteArray} {t : Nat} {out : ByteArray} {t' : Nat}
    (h : decodeAt (specFmt fmt) data t = .ok (out, t')) : runPeak fmt data t = out.size := by
  cases fmt with
  | Raw =>
    simp only [specFmt, decodeAt, rawAt, inflateAt, bind, Except.bind] at h
    rcases hR : inflateRun data t 32768 with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> simp only [hR, reduceCtorEq] at h
    cases h
    simp [runPeak, hR]
  | Zlib =>
    have hb := zlibAt_bounds h
    have h2 : t + 2 ≤ data.size := by omega
    by_cases hh : HdrOk data[t]!.toNat data[t + 1]!.toNat
    · change zlibAt data t = _ at h
      rw [zlibAt_run data t h2 hh] at h
      rcases hR : inflateRun data (t + 2) (2 ^ (data[t]!.toNat / 16 + 8)) with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;>
        simp only [hR, reduceCtorEq] at h
      simp only [bind, Except.bind] at h
      rcases hu : u32be data ((st.pos + 7) / 8) with e | v <;> simp only [hu, reduceCtorEq] at h
      split at h
      · cases h
      · cases h
        simp [runPeak, hR]
    · exact absurd h (zlibAt_bad data t h2 hh _)
  | Gzip =>
    change gzipAt data t = _ at h
    rcases hh : gzipHeader data t with e | ⟨hd, i⟩
    · simp [gzipAt, gzipHeaderEnd_eq, hh, bind, Except.bind] at h
    by_cases hi : i ≤ data.size
    · rw [gzipAt_run data t hh hi] at h
      rcases hR : inflateRun data i with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> simp only [hR, reduceCtorEq] at h
      simp only [bind, Except.bind] at h
      rcases hu : u32le data ((st.pos + 7) / 8) with e | v <;> simp only [hu, reduceCtorEq] at h
      split at h
      · cases h
      rcases hu' : u32le data ((st.pos + 7) / 8 + 4) with e | v' <;> simp only [hu', reduceCtorEq] at h
      split at h
      · cases h
      · cases h
        simp [runPeak, hh, hR]
    · exact absurd h (gzipAt_past data t (fun hd' i' h' => by rw [hh] at h'; cases h'; omega) _)

/-! ## The spec's gzip members -/

theorem starts_eq {input : Bytes} {data : ByteArray} (hr : Rep input data) (i : Nat) (hi : i + 2 < 2 ^ 31) :
    «core:deflate/starts_gzip_member» (sliceOf input) (Int32.ofNat i) = pure (startsGzipMember data i) := by
  have := hr.hsz
  have := hr.h30
  by_cases h : i + 1 < data.size
  · wado_step [«core:deflate/starts_gzip_member», sliceOf, hr.hu, hr.hd, Nat.zero_add, startsGzipMember, h,
      Zlib.get!_eq]
  · wado_step [«core:deflate/starts_gzip_member», sliceOf, hr.hu, startsGzipMember, h]

/-- The most output `decompress.members` holds while it decodes a member,
reading from `i` with `fuel` and `acc` bytes of output ahead. -/
def gzRun (data : ByteArray) (acc i : Nat) : Nat → Nat
  | 0 => acc
  | f + 1 =>
    if startsGzipMember data i then
      match gzipAt data i with
      | .ok (more, next) => gzRun data (acc + more.size) next f
      | .error _ => acc + runPeak .Gzip data i
    else acc

theorem gzRun_ge (data : ByteArray) : ∀ f acc i, acc ≤ gzRun data acc i f
  | 0, _, _ => Nat.le_refl _
  | f + 1, acc, i => by
    simp only [gzRun]
    split
    · split
      · exact Nat.le_trans (Nat.le_add_right _ _) (gzRun_ge data f _ _)
      · exact Nat.le_add_right _ _
    · exact Nat.le_refl _

theorem gzRun_ok (data : ByteArray) (acc i f : Nat) {more : ByteArray} {next : Nat}
    (hs : startsGzipMember data i = true) (hg : gzipAt data i = .ok (more, next)) :
    gzRun data acc i (f + 1) = gzRun data (acc + more.size) next f := by
  simp only [gzRun, hs, ↓reduceIte, hg]

/-- A member ahead holds what came before it and what it decodes. -/
theorem gzRun_starts (data : ByteArray) (acc i f : Nat) (hs : startsGzipMember data i = true) :
    acc + runPeak .Gzip data i ≤ gzRun data acc i (f + 1) := by
  rcases hg : gzipAt data i with e | ⟨more, next⟩
  · simp only [gzRun, hs, ↓reduceIte, hg]
    exact Nat.le_refl _
  · rw [gzRun_ok data acc i f hs hg, decodeAt_peak (fmt := .Gzip) hg]
    exact gzRun_ge data f _ _

/-- What `decompress.members` returns holds the output it started from, and
is as long as `gzRun` says. -/
theorem members_grow (data : ByteArray) : ∀ f (acc : ByteArray) i out n,
    Zlib.decompress.members data acc i f = .ok (out, n) → acc.size ≤ out.size ∧ gzRun data acc.size i f = out.size
  | 0, acc, i, out, n, h => by
    simp only [Zlib.decompress.members, Except.ok.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    exact ⟨Nat.le_refl _, rfl⟩
  | f + 1, acc, i, out, n, h => by
    rcases hs : startsGzipMember data i with _ | _
    · simp only [Zlib.decompress.members, hs, Bool.false_eq_true, ↓reduceIte, Except.ok.injEq, Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      refine ⟨Nat.le_refl _, ?_⟩
      simp only [gzRun, hs, Bool.false_eq_true, ↓reduceIte]
    · simp only [Zlib.decompress.members, hs, ↓reduceIte] at h
      rcases hg : gzipAt data i with e | ⟨more, next⟩ <;> rw [hg] at h
      · cases h
      · simp only [bind, Except.bind] at h
        obtain ⟨h1, h2⟩ := members_grow data f _ next out n h
        rw [ByteArray.size_append] at h1 h2
        rw [gzRun_ok data _ i f hs hg]
        exact ⟨by omega, h2⟩

/-- The members `decompress .gzip` decodes, before its check for trailing data. -/
abbrev gzWhole (data : ByteArray) : Except Error (ByteArray × Nat) :=
  gzipAt data 0 >>= fun (out, t) => Zlib.decompress.members data out t data.size

/-- The most output there is while a gzip member decodes. -/
def gzTail (data : ByteArray) : Nat :=
  match gzipAt data 0 with
  | .ok (out, t) => gzRun data out.size t data.size
  | .error _ => runPeak .Gzip data 0

theorem gzTail_peak (data : ByteArray) : runPeak .Gzip data 0 ≤ gzTail data := by
  rcases hg : gzipAt data 0 with e | ⟨out, t⟩
  · simp only [gzTail, hg, Nat.le_refl]
  · simp only [gzTail, hg, decodeAt_peak (fmt := .Gzip) hg]
    exact gzRun_ge data _ _ _

theorem gzWhole_peak (data : ByteArray) (r : ByteArray × Nat) (hW : gzWhole data = .ok r) :
    r.1.size ≤ gzTail data := by
  rcases hg : gzipAt data 0 with e | ⟨out, t⟩ <;> simp only [gzWhole, hg, bind, Except.bind] at hW
  · cases hW
  · simp only [gzTail, hg]
    rw [(members_grow data _ out t r.1 r.2 hW).2]
    exact Nat.le_refl _

/-! ## The frame `decode_whole` starts from, and the drops after it -/

/-- Dropping three blocks the heap owns leaves only the blocks `E` it holds
besides them. -/
theorem drops3 {α : Type} {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} {E : List (Nat × Nat)} (v : α)
    (mem : Mem) (F P1 B1 P2 B2 P3 B3 : Nat) (h : Heap bs bins fr mem)
    (h1 : Owns mem P1 B1) (h2 : Owns mem P2 B2) (h3 : Owns mem P3 B3)
    (h12 : (P2, B2) ∈ mem.blocks → P2 ≠ P1) (h13 : (P3, B3) ∈ mem.blocks → P3 ≠ P1)
    (h23 : (P3, B3) ∈ mem.blocks → P3 ≠ P2) (hall : ∀ x ∈ mem.blocks, x.1 = P1 ∨ x.1 = P2 ∨ x.1 = P3 ∨ x ∈ E) :
    ∃ mem', («core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat P1, bytes := Int32.ofNat B1 } >>= fun _ =>
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat P2, bytes := Int32.ofNat B2 } >>= fun _ =>
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat P3, bytes := Int32.ofNat B3 } >>= fun _ => pure v) mem F = .ok (v, mem') ∧
      ∀ x ∈ mem'.blocks, x ∈ E := by
  obtain ⟨m1, bs1, bins1, d1, hh1, hk1, hb1⟩ := drop_ok mem F P1 B1 h h1
  have h2' : Owns m1 P2 B2 := h2.imp (fun hq => hk1 _ hq (h12 hq)) id
  obtain ⟨m2, bs2, bins2, d2, hh2, hk2, hb2⟩ := drop_ok m1 F P2 B2 hh1 h2'
  have h3' : Owns m2 P3 B3 := h3.imp (fun hq => hk2 _ (hk1 _ hq (h13 hq)) (h23 hq)) id
  obtain ⟨m3, -, -, d3, -, -, hb3⟩ := drop_ok m2 F P3 B3 hh2 h3'
  refine ⟨m3, by rw [bind_ok _ _ _ _ _ _ d1, bind_ok _ _ _ _ _ _ d2, bind_ok _ _ _ _ _ _ d3]; rfl,
    fun x hx => ?_⟩
  obtain ⟨hx2, hx3⟩ := hb3 x hx
  obtain ⟨hx1, hxP2⟩ := hb2 x hx2
  obtain ⟨hx0, hxP1⟩ := hb1 x hx1
  rcases hall x hx0 with h | h | h | h
  · exact absurd h hxP1
  · exact absurd h hxP2
  · exact absurd h hx3
  · exact h

/-- Dropping the table block at `Q`, the output's at `P` and the input's at `p`
leaves only the blocks `E`. -/
def DropsTo (E : List (Nat × Nat)) (Q P B p n : Nat) (mem : Mem) (F : Nat) : Prop :=
  ∀ {α : Type} (v : α), ∃ mem', («core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
      { ptr := Int32.ofNat Q, bytes := Int32.ofNat 5800 } >>= fun _ =>
    «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
      { ptr := Int32.ofNat P, bytes := Int32.ofNat B } >>= fun _ =>
    «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
      { ptr := Int32.ofNat p, bytes := Int32.ofNat n } >>= fun _ => pure v) mem F = .ok (v, mem') ∧
    ∀ x ∈ mem'.blocks, x ∈ E

/-- What the drops that end `decompress` and `decode` read of the stream: no
flag says a block moved out, and dropping its table block, its output's and
the input's at `p` leaves only the blocks `E`. -/
def Dropped (z : IS) (p n : Nat) (E : List (Nat × Nat)) (mem : Mem) (F : Nat) : Prop :=
  z.«$moved» = false ∧ z.state.«$moved» = false ∧ z.output.«$moved» = false ∧ z.output.bytes.«$moved» = false ∧
    ∃ Q P B, z.state.codes = codesAt Q ∧ z.output.bytes.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B } ∧
      DropsTo E Q P B p n mem F

/-- Dropping the table block, the output's and the input's leaves only the
blocks `E`, the only others `OutG` lets the heap hold. -/
theorem outG_drops3 {base s Pi mi Q : Nat} {pre : ByteArray} {E : List (Nat × Nat)} {Fr : Mem → Prop}
    {bytes : Arr} {out : ByteArray} {mem : Mem} (h : OutG base s pre (blks Pi mi Q) E Fr bytes out mem)
    (hPQ : Pi ≠ Q) (F : Nat) :
    ∃ P B, bytes.block = { ptr := Int32.ofNat P, bytes := Int32.ofNat B } ∧ bytes.«$moved» = false ∧
      DropsTo E Q P B Pi mi mem F := by
  obtain ⟨P, B, cap, hb, -, -, -, -, -, hmv, ⟨-, -, -, -, -, hoP, hS, hA, bs, bins, fr, -, hh, -, -⟩, -⟩ := h
  obtain ⟨hQ, hQP⟩ := hS (Q, 5800) (by simp [blks])
  obtain ⟨hp, hpP⟩ := hS (Pi, mi) (by simp [blks])
  refine ⟨P, B, hb, hmv, fun v => drops3 v mem F Q 5800 P B Pi mi hh (Or.inl hQ) hoP (Or.inl hp)
    (fun _ => fun e => hQP e.symm) (fun _ => hPQ) (fun _ => hpP) fun x hx => ?_⟩
  rcases hA x hx with h | h | h
  · exact .inr (.inl h)
  · simp only [blks, List.mem_cons, List.not_mem_nil, or_false] at h
    rcases h with rfl | rfl
    · exact .inl rfl
    · exact .inr (.inr (.inl rfl))
  · exact .inr (.inr (.inr h))

/-- Once `whole` has made the table block at `Q` beside the input's at `p`, the
loop's frame holds for an empty output. -/
theorem start_frame {data : ByteArray} {p Q c : Nat} {E : List (Nat × Nat)} {mem2 mem3 : Mem}
    {bs3 : List Blk} {bins3 : Nat → List Nat} {fr3 : Nat} (st : St) (hfx : st.fixed = false)
    (hhold : Holds p data 0 data.size mem2) (hin : (p, data.size) ∈ mem2.blocks)
    (hall : ∀ x ∈ mem2.blocks, x = (p, data.size) ∨ x ∈ E)
    (hH3 : Heap bs3 bins3 fr3 mem3) (hbl3 : mem3.blocks = (Q, 5800) :: mem2.blocks)
    (hsz : mem2.bytes.size ≤ mem3.bytes.size) (hdis : ∀ q m, (q, m) ∈ mem2.blocks → q + m ≤ Q ∨ Q + 5800 ≤ q)
    (hko : KeepsOthers mem2 mem3 Q) :
    p ≠ Q ∧ OutG fr3 0 .empty (blks p data.size Q) E (Kept data p Q st) (newOut c).bytes .empty mem3 := by
  have hQ3 : (Q, 5800) ∈ mem3.blocks := by rw [hbl3]; exact List.mem_cons_self
  have hp3 : (p, data.size) ∈ mem3.blocks := by rw [hbl3]; exact List.mem_cons_of_mem _ hin
  have hbQ := hH3.block hQ3
  have hbp := hH3.block hp3
  have hpQ : p ≠ Q := by have := hdis p data.size hin; omega
  have hh3 : Holds p data 0 data.size mem3 :=
    Holds.kept hhold (Nat.le_trans hhold.1 hsz) (Nat.le_refl _) (Nat.le_refl _) (Or.inl hin)
      fun _ j h1 h2 => hko p data.size hin hpQ j h1 h2
  refine ⟨hpQ, 0, 0, 0, rfl, rfl, Nat.le_refl _, Nat.le_refl _, by decide, Nat.zero_le _, rfl,
    ⟨Nat.zero_le _, Nat.zero_le _, Nat.zero_le _, ⟨hh3, fun h => by rw [hfx] at h; cases h⟩,
      ⟨by simp, by simp, fun k _ hk => absurd hk (by simp)⟩, Or.inr ⟨rfl, rfl⟩, fun x hx => ?_, fun x hx => ?_,
      bs3, bins3, fr3, 0, hH3, by omega, Or.inl ⟨rfl, rfl⟩⟩,
    ⟨by simp, by simp, fun k _ hk => absurd hk (by simp)⟩⟩
  · simp only [blks, List.mem_cons, List.not_mem_nil, or_false] at hx
    rcases hx with rfl | rfl
    · exact ⟨hQ3, by omega⟩
    · exact ⟨hp3, by omega⟩
  · rw [hbl3, List.mem_cons] at hx
    rcases hx with rfl | hx
    · exact .inr (.inl (by simp [blks]))
    · rcases hall x hx with rfl | h
      · exact .inr (.inl (by simp [blks]))
      · exact .inr (.inr h)

/-! ## An empty raw stream -/

/-- On an empty input `decode_whole` fails reading a raw stream's first block
header, and leaves the memory as it found it. -/
theorem raw_empty (input : Input) (z : IS) (F : Nat) (hpi : input.block.ptr = Int32.ofNat 0)
    (hil : input.len = Int32.ofNat 0) (hf : z.format = .Raw) (hp : z.part = .Body) (hblk : z.block = .None)
    (hh : z.state.hold = 0) (hb : z.state.bits = 0) (he : z.state.«end» = Int32.ofNat 0) (hF : 2 ^ 16 < F)
    (mem : Mem) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_whole» z input (Int32.ofNat 0)) (· = mem)
      (fun r m => m = mem ∧ (∃ e, r.1 = .Err e) ∧ r.2.state.codes = z.state.codes ∧
        r.2.state.«$moved» = z.state.«$moved» ∧ r.2.output = z.output ∧ r.2.«$moved» = z.«$moved») := by
  have hst : { z.state with next := Int32.ofNat 0, «end» := Int32.ofNat 0 } = seek z.state .empty 0 0 :=
    seek_start z.state .empty 0 hh hb he
  have hz : startAt z 0 ByteArray.empty.size =
      withB (startAt z 0 0) (seek z.state .empty 0 0) z.output .None z.last_block := by
    simp only [startAt, withB, ByteArray.size_empty, ← hst]
    cases z
    simp only at hblk ⊢
    rw [hblk]
  refine decode_whole_of (data := .empty) hil (by rw [hf]; simp [least]) (by decide) (decode_parts_of ?_)
  refine loopN_step' (S' := fun _ _ => False) (by omega) ?_ (fun _ _ h => h.elim)
  rw [parts_body input (startAt z 0 ByteArray.empty.size) default hp]
  simp only [«core:deflate/core:deflate/InflateStream::decode_body»,
    «core:deflate/core:deflate/InflateStream::decode_blocks», bind_assoc]
  rw [hz]
  have hloop : Reaches F (Wado.loop (withB (startAt z 0 0) (seek z.state .empty 0 0) z.output .None z.last_block,
      (default : RU)) (body input)) (· = mem) (fun r m => m = mem ∧
        r = (1, (withB (startAt z 0 0) (seek z.state .empty 0 0) z.output .None z.last_block,
          .Err .TruncatedDeflateData))) := by
    refine reaches_loop (loopN_step' (S' := fun _ _ => False) (by omega) ?_ (fun _ _ h => h.elim))
    rw [body_none]
    simp only [«core:deflate/open_block», bind_assoc]
    refine Reaches.bind_yields (need_bits_checked_yields z.state .empty input 0 0 0 3 F hpi
      ⟨by decide, rfl, Nat.le_refl _, by decide⟩ he (by decide) (by omega))
      (fun _ _ => ⟨Nat.zero_le _, by decide, fun k _ hk => absurd hk (Nat.not_lt_zero _)⟩) ?_
    simp only [show ¬ (0 + 3 ≤ ByteArray.empty.size * 8) by decide, ↓reduceIte, pure_bind, openedN]
    refine reaches_pure fun m hm => ⟨hm, ?_⟩
    simp only [withB, seek]
  refine Reaches.bind hloop ?_
  rintro ⟨e, y, ret⟩ m ⟨rfl, hr⟩
  simp only [Prod.mk.injEq] at hr
  obtain ⟨rfl, rfl, rfl⟩ := hr
  simp only [show ((1 : Nat) == 1) = true from rfl, ↓reduceIte, pure_bind, withB, startAt, hf]
  refine ⟨_, m, rfl, rfl, ?_⟩
  dsimp only
  exact ⟨fun _ => ⟨by simp [hp], by simp [hp]⟩, fun e' _ => ⟨rfl, ⟨e', rfl⟩, rfl, rfl, rfl, rfl⟩⟩

/-! ## `decompress`'s loop over the gzip members after the first -/

/-- The stream `next_member` leaves: where the output holds so far, ready for
a header. -/
def nextOf (z : IS) : IS :=
  { z with
    output := { z.output with start := z.output.len }, part := .Header, checksum := initChk .Gzip, total := 0,
    header := newHeader }

theorem header_new : «core:deflate/core:deflate/GzipHeader::new» = pure newHeader := rfl

theorem next_member_ok (z : IS) (hp : z.part = .End) (hf : z.format = .Gzip) :
    «core:deflate/core:deflate/InflateStream::next_member» z = pure ((), nextOf z) := by
  simp only [«core:deflate/core:deflate/InflateStream::next_member»,
    «core:deflate/core:deflate/InflateStream::is_finished», hp, hf, ↓reduceIte, Bool.not_true,
    Bool.false_eq_true, pure_bind, show («core:deflate/Format».Gzip == «core:deflate/Format».Gzip) = true from rfl,
    «core:deflate/core:deflate/InflateStream::next_member$unchecked», initial_checksum_eq, header_new]
  unfold nextOf
  rw [hf]

theorem OutG.shift {base s : Nat} {pre : ByteArray} {S E : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (hpre : pre.size = s) (h : OutG base s pre S E Fr bytes out mem) :
    OutG base (s + out.size) (pre ++ out) S E Fr bytes .empty mem := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hA⟩, hH⟩ := h
  have hall := Holds.append (b := out) hpr (by rw [hpre]; exact hH)
  have hz : ByteArray.empty.size = 0 := ByteArray.size_empty
  exact ⟨P, B, cap, e1, e2, by rw [hz]; exact e3, e4, e5, by rw [hz]; exact e6, e7, ⟨b1, b2, b3, hF0, hall, hA⟩,
    by rw [hz]; omega, by rw [hz]; omega, fun k _ hk => absurd hk (by rw [hz]; exact Nat.not_lt_zero _)⟩

theorem OutG.unshift {base s : Nat} {pre : ByteArray} {S E : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {mem : Mem} (hpre : pre.size = s) (h : OutG base s pre S E Fr bytes .empty mem) :
    OutG base 0 .empty S E Fr bytes pre mem := by
  obtain ⟨P, B, cap, e1, e2, e3, e4, e5, e6, e7, ⟨b1, b2, b3, hF0, hpr, hA⟩, -⟩ := h
  have hz : ByteArray.empty.size = 0 := ByteArray.size_empty
  rw [hz, Nat.add_zero] at e3 e6
  exact ⟨P, B, cap, e1, e2, by rw [Nat.zero_add, hpre]; exact e3, e4, e5, by rw [Nat.zero_add, hpre]; exact e6, e7,
    ⟨b1, b2, b3, hF0, ⟨by rw [hz]; omega, by rw [hz]; omega, fun k _ hk => absurd hk (by rw [hz]; exact Nat.not_lt_zero _)⟩,
      hA⟩, by rw [Nat.add_zero]; exact hpr⟩

abbrev ListRes := «core:prelude/option.wado/Result<core:prelude/list.wado/List<u8>,core:deflate/DeflateError>»

abbrev LoopSt := Input × IS × Int32 × ListRes

/-- Where `decompress` stands past a member that ends at `t`: `acc` decoded,
held past the output's start in the block beside the table block at `Q` and the
input's at `p`. -/
def Mid (fmt : Fmt) (data : ByteArray) (p Q mx base : Nat) (E : List (Nat × Nat)) (acc : ByteArray) (t : Nat) :
    LoopSt → Mem → Prop
  | (lin, z, k, _), mem => lin = linAt p data.size ∧ k = Int32.ofNat t ∧ t ≤ data.size ∧ acc.size ≤ mx ∧
    z.format = fmt ∧ z.part = .End ∧ z.window = 32768 ∧ z.block = .None ∧ z.keeps_header = (fmt == .Gzip) ∧
    z.«$moved» = false ∧ ∃ st bytes o, z.state = st ∧ Base st data Q ∧ st.hold = 0 ∧ st.bits = 0 ∧
      z.output = outWith o bytes acc.size ∧ o.max = Int32.ofNat mx ∧ o.«$moved» = false ∧
      (fmt ≠ .Zlib → o.window = 32768) ∧
      OutG base acc.size acc (blks p data.size Q) E (Kept data p Q st) bytes .empty mem

/-- Where the loop stands, for the spec's result `W` of the members from the
first's end. -/
def MInv (data : ByteArray) (p Q mx Lc base : Nat) (E : List (Nat × Nat)) (W : Except Error (ByteArray × Nat)) :
    Nat → LoopSt → Mem → Prop
  | n, s, mem => ∃ acc t f, n = data.size - t ∧ data.size ≤ t + f ∧ Zlib.decompress.members data acc t f = W ∧
    gzRun data acc.size t f ≤ Lc ∧ Mid .Gzip data p Q mx base E acc t s mem

/-- How the loop leaves for the spec's result `W`: where the spec ends, or
with an error, `OutputExceedsMax` where the spec succeeds, every block dropped
but the blocks `E`. -/
def LPost (fmt : Fmt) (W : Except Error (ByteArray × Nat)) (data : ByteArray) (p Q mx base : Nat)
    (E : List (Nat × Nat)) : Nat × LoopSt → Mem → Prop
  | (0, s), mem => ∃ acc t, W = .ok (acc, t) ∧ Mid fmt data p Q mx base E acc t s mem
  | (1, (_, _, _, ret)), mem => (∃ e, ret = .Err e ∧ ∀ r, W = .ok r → mx < r.1.size ∧ e = .OutputExceedsMax) ∧
      ∀ x ∈ mem.blocks, x ∈ E
  | _, _ => False

/-- A pass of the loop decodes the member at `t` as the spec does, or leaves:
where no member starts, or on an error. -/
theorem member_step {inp : Bytes} {data : ByteArray} (hr : Rep inp data) {p Q mx Lc base F : Nat}
    {E : List (Nat × Nat)} {W : Except Error (ByteArray × Nat)} (hPi : p + data.size < 2 ^ 32) (hPQ : p ≠ Q)
    (hmx : mx + 273 < 2 ^ 31) (hmem : base + 8 * (min mx Lc + 273) + 1024 < 2 ^ 32)
    (hds : 4 * data.size + 8 < 2 ^ 30) (hF : 2 ^ 31 + data.size * 8 < F) (n : Nat) (s : LoopSt) :
    Reaches F («core:deflate/core:deflate/decompress<&core:prelude/bytes.wado/ByteList>$loop_1» .Gzip
        (sliceOf inp) s) (MInv data p Q mx Lc base E W n s)
      (fun r mem => match r with
        | .next s' => ∃ n', n' < n ∧ MInv data p Q mx Lc base E W n' s' mem
        | .done e z => LPost .Gzip W data p Q mx base E (e, z) mem) := by
  obtain ⟨lin, z, k, ret⟩ := s
  intro mem hI
  obtain ⟨acc, t, f, rfl, hf, hW, hL, rfl, rfl, ht, hacc, hzf, hzp, hzw, hzb, hzk, hzm, st, bytes, o, hzs, hB, hh0,
    hb0, hzo, hom, homv, how, hO⟩ := hI
  have h30 := hr.h30
  simp only [«core:deflate/core:deflate/decompress<&core:prelude/bytes.wado/ByteList>$loop_1»,
    show («core:deflate/Format».Gzip == «core:deflate/Format».Gzip) = true from rfl, ↓reduceIte,
    starts_eq hr t (by omega), pure_bind]
  rcases hs : startsGzipMember data t with _ | _
  · simp only [Bool.not_false, ↓reduceIte]
    refine ⟨_, mem, rfl, acc, t, ?_, rfl, rfl, ht, hacc, hzf, hzp, hzw, hzb, hzk, hzm, st, bytes, o, hzs, hB, hh0,
      hb0, hzo, hom, homv, how, hO⟩
    rw [← hW]
    cases f <;> simp only [Zlib.decompress.members, hs, Bool.false_eq_true, ↓reduceIte]
  have ht1 : t + 1 < data.size := by
    simp only [startsGzipMember, Bool.and_eq_true, decide_eq_true_eq] at hs; omega
  obtain ⟨g, rfl⟩ : ∃ g, f = g + 1 := ⟨f - 1, by omega⟩
  simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte, next_member_ok z hzp hzf, pure_bind]
  have hLc : acc.size + runPeak .Gzip data t ≤ Lc := Nat.le_trans (gzRun_starts data acc.size t g hs) hL
  have hw : o.window = 32768 := how fun h => nomatch h
  -- `omega` exceeds the recursion depth on these.
  have hF1 : 2 ^ 27 + 33 < F := Nat.lt_of_le_of_lt (show 2 ^ 27 + 33 ≤ 2 ^ 31 + data.size * 8 by omega) hF
  have hF2 : data.size * 8 + 2 ^ 16 < F := Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 31 + data.size * 8 by omega) hF
  have hF3 : 2 * (data.size * 8 + 1) + 1 < F := Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 31 + data.size * 8 by omega) hF
  have hF4 : 2 ^ 31 < F := Nat.lt_of_le_of_lt (Nat.le_add_right _ _) hF
  have L : Loop (linAt p data.size) data p data.size Q { o with start := Int32.ofNat acc.size } base acc.size mx Lc
      32768 F acc :=
    { hpi := rfl, hil := rfl, hdi := Nat.le_refl _, hPi, hPQ,
      oq := ⟨rfl, Nat.le_refl _, hom, hw, by decide, hmx⟩, hmem, hF := hF1, hFd := hF2, hFl := hF3 }
  have fr : Fresh data Q .Gzip (nextOf z) { o with start := Int32.ofNat acc.size } bytes acc.size st :=
    { hfmt := hzf, hck := rfl, htot := rfl, hblk := hzb, hst := hzs, hB, hhold := hh0, hbits := hb0,
      hout := by simp only [nextOf, hzo, outWith], hwin := hzw }
  refine Reaches.bind (member_reaches L hLc fr rfl (fun _ => ⟨rfl, rfl, rfl⟩) ht (by omega) (fun _ => hds) hacc hF4) ?_
    mem hO
  rintro ⟨r, z'⟩
  rcases r with k' | e
  · rintro m ⟨out, t', st', bytes', w', c, tt, h, lb, hz, rfl, hsm, rfl, hB', hh', hb', -, hO', hw', ht'⟩
    have hte := decodeAt_least hz
    simp only [least] at hte
    have hz' : gzipAt data t = .ok (out, t') := hz
    rw [gzRun_ok data acc.size t g hs hz'] at hL
    refine ⟨_, m, rfl, data.size - t', by omega, acc ++ out, t', g, rfl, by omega, ?_, by
      rw [ByteArray.size_append]; exact hL, rfl, rfl, ht', by rw [ByteArray.size_append]; exact hsm, hzf, rfl, hzw,
      rfl, hzk, hzm, st', bytes', { o with start := Int32.ofNat acc.size }, rfl, hB', hh', hb', ?_, hom, homv,
      fun _ => hw, by rw [ByteArray.size_append]; exact OutG.shift rfl hO'⟩
    · rw [← hW]
      simp only [Zlib.decompress.members, hs, ↓reduceIte, hz', bind, Except.bind]
    · rw [hw' fun h => nomatch h]
      simp only [ended, withWin, ByteArray.size_append]
  · rintro m ⟨hE, st', bytes', out, w', blk, lb, pt, c, tt, h, rfl, hc', hm', hO'⟩
    have hE' : ∀ r, W = .ok r → mx < r.1.size ∧ e = .OutputExceedsMax := by
      rintro ⟨r1, r2⟩ hWr
      rw [← hW] at hWr
      simp only [Zlib.decompress.members, hs, ↓reduceIte] at hWr
      rcases hg : gzipAt data t with e' | ⟨more, next⟩ <;> rw [hg] at hWr
      · cases hWr
      · simp only [bind, Except.bind] at hWr
        have h1 := (members_grow data g _ next r1 r2 hWr).1
        rw [ByteArray.size_append] at h1
        obtain ⟨hlt, he⟩ := hE _ hg
        exact ⟨by dsimp only at hlt ⊢; omega, he⟩
    obtain ⟨P, B, hb1, hbmv, hd⟩ := outG_drops3 hO' hPQ F
    simp only [nextOf, outWith, withWin, hzm, hm', hc', homv, hbmv, hb1, Bool.not_false, ↓reduceIte,
      Nat.reduceMul]
    exact ⟨_, _, (hd _).choose_spec.1, ⟨e, rfl, hE'⟩, (hd _).choose_spec.2⟩

/-- Past a member, the stream's blocks are the ones its drops take. -/
theorem Mid.dropped {fmt : Fmt} {data : ByteArray} {p Q mx base : Nat} {E : List (Nat × Nat)} {acc : ByteArray}
    {t : Nat} {lin : Input} {z : IS} {k : Int32} {ret : ListRes} {mem : Mem}
    (h : Mid fmt data p Q mx base E acc t (lin, z, k, ret) mem) (hPQ : p ≠ Q) (F : Nat) :
    Dropped z p data.size E mem F := by
  obtain ⟨-, -, -, -, -, -, -, -, -, hzm, st, bytes, o, hzs, hB, -, -, hzo, -, homv, -, hO⟩ := h
  obtain ⟨P, B, hb, hbm, hd⟩ := outG_drops3 hO hPQ F
  exact ⟨hzm, by rw [hzs]; exact hB.hm, by rw [hzo]; exact homv, by rw [hzo]; exact hbm, Q, P, B,
    by rw [hzs]; exact hB.hc, by rw [hzo]; exact hb, hd⟩

/-! ## The first member -/

/-- How the first `decode_whole` leaves, for the spec's member at the start:
past it, or on an error where the spec errs or passes `max`, the stream's
blocks ready to drop. `z0` is the stream it started from. -/
def FirstPost (fmt : Fmt) (data : ByteArray) (p Q mx base : Nat) (E : List (Nat × Nat)) (F : Nat) (z0 : IS) :
    RI × IS → Mem → Prop
  | (.Ok k, z), mem => ∃ out t, decodeAt (specFmt fmt) data 0 = .ok (out, t) ∧ HdOf fmt data 0 z0.keeps_header z0.header z.header ∧
      Mid fmt data p Q mx base E out t (linAt p data.size, z, k, default) mem
  | (.Err e, z), mem => (∀ r, decodeAt (specFmt fmt) data 0 = .ok r → mx < r.1.size ∧ e = .OutputExceedsMax) ∧
      Dropped z p data.size E mem F

/-- From the input copied to the block at `p` in a heap whose other blocks are
`E`, `whole` opens a stream and its `decode_whole` reads the first member as
the spec does. `Lc` bounds what the members write. -/
theorem first_member {input : Bytes} {data : ByteArray} (hr : Rep input data) (fmt : Fmt) (mx Lc F : Nat)
    {bs : List Blk} {bins : Nat → List Nat} {fr p : Nat} {E : List (Nat × Nat)} (mem2 : Mem)
    (hH : Heap bs bins fr mem2) (hhold : Holds p data 0 data.size mem2)
    (hin : 0 < data.size → (p, data.size) ∈ mem2.blocks) (hp0 : data.size = 0 → p = 0)
    (hall : ∀ x ∈ mem2.blocks, x = (p, data.size) ∨ x ∈ E) (hp32 : p + data.size < 2 ^ 32)
    (hmx : mx < 2 ^ 31) (hds : fmt = .Gzip → 4 * data.size + 8 < 2 ^ 30) (hLc : runPeak fmt data 0 ≤ Lc)
    (hroom : fr + wide 5800 + 8 * (min (clampMax mx) Lc + 273) + 1024 < 2 ^ 32)
    (hF16 : 2 ^ 31 + data.size * 16 < F) :
    ∃ Q base mem3 r mem4, «core:deflate/core:deflate/InflateStream::whole» fmt (Int32.ofNat mx) mem2 F =
        .ok (newStream fmt Q (newOut (clampMax mx)), mem3) ∧
      «core:deflate/core:deflate/InflateStream::decode_whole» (newStream fmt Q (newOut (clampMax mx)))
        (linAt p data.size) (Int32.ofNat 0) mem3 F = .ok (r, mem4) ∧
      p ≠ Q ∧ base + 8 * (min (clampMax mx) Lc + 273) + 1024 < 2 ^ 32 ∧
      FirstPost fmt data p Q (clampMax mx) base E F (newStream fmt Q (newOut (clampMax mx))) r mem4 := by
  have h30 := hr.h30
  have hF : 2 ^ 31 + data.size * 8 < F := Nat.lt_of_le_of_lt (by omega) hF16
  have hcm : clampMax mx ≤ mx ∧ clampMax mx + 273 < 2 ^ 31 := by unfold clampMax; omega
  have hbsl : bs.length + 33 < F := by
    have := hH.core.tiles.length
    have := hH.core.hfr32
    omega
  have hw58 : wide 5800 = 5824 := rfl
  have hF58 : 5800 < F := Nat.lt_of_le_of_lt (show 5800 ≤ 2 ^ 31 + data.size * 8 by omega) hF
  rw [hw58] at hroom
  obtain ⟨mem3, Q, bs3, bins3, fr3, hw, hH3, hfr3, hbl3, hsz3, hdis, hko⟩ :=
    whole_ok fmt mx mem2 F hmx hH hbsl hF58
      (by rw [hw58]; exact Nat.lt_of_le_of_lt (Nat.le_trans (Nat.le_add_right _ _) (Nat.le_add_right _ _)) hroom)
  rw [hw58] at hfr3
  have hQ3 : (Q, 5800) ∈ mem3.blocks := by rw [hbl3]; exact List.mem_cons_self
  have hbQ := hH3.block hQ3
  have hpQ : p ≠ Q := by
    by_cases h0 : data.size = 0
    · rw [hp0 h0]; omega
    · have := hdis p data.size (hin (by omega)); omega
  have hbase : fr3 + 8 * (min (clampMax mx) Lc + 273) + 1024 < 2 ^ 32 :=
    Nat.lt_of_le_of_lt (Nat.add_le_add_right (Nat.add_le_add_right hfr3 _) _) hroom
  -- What every way to an error before the member's frame drops.
  have hz0 : Dropped (newStream fmt Q (newOut (clampMax mx))) p data.size E mem3 F := by
    refine ⟨rfl, rfl, rfl, rfl, Q, 0, 0, rfl, rfl, fun v => drops3 v mem3 F Q 5800 0 0 p data.size hH3
      (Or.inl hQ3) (Or.inr ⟨rfl, rfl⟩) ?_ (fun h => absurd (hH3.block h).1 (Nat.lt_irrefl 0)) (fun _ => hpQ)
      (fun h => by have := (hH3.block h).1; omega) fun x hx => ?_⟩
    · by_cases h0 : data.size = 0
      · exact Or.inr ⟨hp0 h0, h0⟩
      · exact Or.inl (by rw [hbl3]; exact List.mem_cons_of_mem _ (hin (by omega)))
    · rw [hbl3, List.mem_cons] at hx
      rcases hx with rfl | hx
      · exact .inl rfl
      · rcases hall x hx with rfl | h
        · exact .inr (.inr (.inl rfl))
        · exact .inr (.inr (.inr h))
  refine ⟨Q, fr3, mem3, ?_⟩
  by_cases hsh : data.size < 0 + least fmt
  · exact ⟨_, mem3, hw, decode_whole_short _ (linAt p data.size) mem3 F rfl (Nat.zero_le _) (by omega) hsh, hpQ,
      hbase, fun r hr => absurd hr (decodeAt_short (Nat.zero_le _) hsh r), hz0⟩
  by_cases hraw : fmt = .Raw ∧ data.size = 0
  · obtain ⟨rfl, h0⟩ := hraw
    have hp := hp0 h0
    obtain ⟨⟨r1, r2⟩, m, hrun, rfl, ⟨e, he⟩, hc, hmv, ho, hm⟩ :=
      raw_empty (linAt p data.size) (newStream .Raw Q (newOut (clampMax mx))) F (by rw [hp]) (by rw [h0]) rfl rfl
        rfl rfl rfl rfl (Nat.lt_of_le_of_lt (show 2 ^ 16 ≤ 2 ^ 31 + data.size * 8 by omega) hF) mem3 mem3 rfl
    dsimp only at he
    subst he
    refine ⟨_, _, hw, hrun, hpQ, hbase, fun r hr => absurd hr (raw_none h0 r), ?_⟩
    obtain ⟨-, -, -, -, Q', P, B, h1, h2, hd⟩ := hz0
    exact ⟨hm, hmv, by rw [ho]; rfl, by rw [ho]; rfl, Q', P, B, by rw [hc]; exact h1, by rw [ho]; exact h2, hd⟩
  have hpos : 0 < data.size := by
    by_cases h0 : data.size = 0
    · cases fmt <;> simp_all [least]
    · omega
  have hnot : 0 + least fmt ≤ data.size := by omega
  obtain ⟨-, hO⟩ := start_frame (c := clampMax mx) (E := E)
    ({ newState 0 0 Q with «end» := Int32.ofNat data.size }) rfl hhold (hin hpos) hall hH3 hbl3 hsz3 hdis hko
  rw [← decode_whole_end _ (linAt p data.size) (Int32.ofNat data.size) rfl hnot (by omega)]
  -- `omega` exceeds the recursion depth on these.
  have hF1 : 2 ^ 27 + 33 < F := Nat.lt_of_le_of_lt (show 2 ^ 27 + 33 ≤ 2 ^ 31 + data.size * 8 by omega) hF
  have hF2 : data.size * 8 + 2 ^ 16 < F := Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 31 + data.size * 8 by omega) hF
  have hF3 : 2 * (data.size * 8 + 1) + 1 < F := Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 31 + data.size * 16 by omega) hF16
  have hF4 : 2 ^ 31 < F := Nat.lt_of_le_of_lt (Nat.le_add_right _ _) hF
  have L : Loop (linAt p data.size) data p data.size Q (newOut (clampMax mx)) fr3 0 (clampMax mx) Lc 32768 F
      .empty :=
    { hpi := rfl, hil := rfl, hdi := Nat.le_refl _, hPi := hp32, hPQ := hpQ,
      oq := ⟨rfl, Nat.le_refl _, rfl, rfl, by decide, hcm.2⟩, hmem := hbase, hF := hF1, hFd := hF2,
      hFl := hF3 }
  have fr : Fresh data Q fmt
      { newStream fmt Q (newOut (clampMax mx)) with
        state := { (newStream fmt Q (newOut (clampMax mx))).state with «end» := Int32.ofNat data.size } }
      (newOut (clampMax mx)) (newOut (clampMax mx)).bytes 0 { newState 0 0 Q with «end» := Int32.ofNat data.size } :=
    { hfmt := rfl, hck := rfl, htot := rfl, hblk := rfl, hst := rfl,
      hB := ⟨rfl, rfl, rfl, ⟨_, rfl, by simp⟩, ⟨_, rfl, by simp⟩⟩, hhold := rfl, hbits := rfl, hout := rfl,
      hwin := rfl }
  obtain ⟨r, mem4, hrun, hpost⟩ := member_reaches L (by simpa using hLc) fr rfl (fun _ => ⟨rfl, rfl, rfl⟩)
    (Nat.zero_le _) (by omega) hds (Nat.zero_le _) hF4 mem3 hO
  refine ⟨r, mem4, hw, hrun, hpQ, hbase, ?_⟩
  obtain ⟨r1, z1⟩ := r
  rcases r1 with k | e
  · obtain ⟨out, t', st', bytes', w', c, tt, h, lb, hz, rfl, hsm, rfl, hB', hh', hb', hHd, hO', hw', ht'⟩ := hpost
    have hO'' := OutG.shift ByteArray.size_empty hO'
    rw [Nat.zero_add, ByteArray.empty_append] at hO''
    refine ⟨out, t', hz, hHd, rfl, rfl, ht', by omega, rfl, rfl, rfl, rfl, rfl, rfl, st', bytes',
      withWin (newOut (clampMax mx)) w', rfl, hB', hh', hb', by simp only [ended, Nat.zero_add], rfl, rfl,
      fun h => hw' h, hO''⟩
  · obtain ⟨hE, st', bytes', out, w', blk, lb, pt, c, tt, h, rfl, hc', hm', hO'⟩ := hpost
    obtain ⟨P, B, hb, hbm, hd⟩ := outG_drops3 hO' hpQ F
    exact ⟨fun r hr => by simpa using hE r hr, rfl, hm', rfl, hbm, Q, P, B, hc', hb, hd⟩


/-! ## The members after the first -/

/-- What `decompress` decodes before its check for trailing data: for gzip
every member, otherwise the one stream. -/
def specWhole : Fmt → ByteArray → Except Error (ByteArray × Nat)
  | .Gzip, data => gzWhole data
  | .Raw, data => rawAt data 0
  | .Zlib, data => zlibAt data 0

/-- The most output there is while `decompress` decodes. -/
def specPeak : Fmt → ByteArray → Nat
  | .Gzip, data => gzTail data
  | .Raw, data => runPeak .Raw data 0
  | .Zlib, data => runPeak .Zlib data 0

/-- From where the first member ends, the loop decodes what the spec does. -/
theorem loop_reaches {inp : Bytes} {data : ByteArray} (hr : Rep inp data) {fmt : Fmt} {p Q mx base F : Nat}
    {E : List (Nat × Nat)} {out : ByteArray} {t : Nat} (hz : decodeAt (specFmt fmt) data 0 = .ok (out, t))
    (hPi : p + data.size < 2 ^ 32) (hPQ : p ≠ Q) (hmx : mx + 273 < 2 ^ 31)
    (hmem : base + 8 * (min mx (specPeak fmt data) + 273) + 1024 < 2 ^ 32)
    (hds : fmt = .Gzip → 4 * data.size + 8 < 2 ^ 30) (hF : 2 ^ 31 + data.size * 8 < F) (s : LoopSt) :
    Reaches F (Wado.loop s («core:deflate/core:deflate/decompress<&core:prelude/bytes.wado/ByteList>$loop_1» fmt
        (sliceOf inp))) (Mid fmt data p Q mx base E out t s) (LPost fmt (specWhole fmt data) data p Q mx base E) := by
  have hn : data.size < F := Nat.lt_of_le_of_lt (show data.size ≤ 2 ^ 31 + data.size * 8 by omega) hF
  cases fmt with
  | Gzip =>
    have hz' : gzipAt data 0 = .ok (out, t) := hz
    show Reaches _ _ _ (LPost .Gzip (gzWhole data) data p Q mx base E)
    intro mem hM
    refine loop_measure _ (MInv data p Q mx (gzTail data) base E (gzWhole data)) _ F
      (fun n s' mem' h => by
        obtain ⟨a, m, e, hq⟩ := member_step (Lc := gzTail data) (E := E) (W := gzWhole data) hr hPi hPQ hmx hmem
          (hds rfl) hF n s' mem' h
        exact ⟨a, m, e, by cases a <;> exact hq⟩)
      (data.size - t) s (by omega) mem
      ⟨out, t, data.size, rfl, by omega, by simp only [gzWhole, hz', bind, Except.bind], by
        simp only [gzTail, hz', Nat.le_refl], hM⟩
  | Raw | Zlib =>
    intro mem hM
    refine loop_measure _ (fun _ s' mem => s' = s ∧ Mid _ data p Q mx base E out t s mem) _ F
      (fun _ s' mem' ⟨hs, hM'⟩ => ⟨.done 0 s, mem', ?_, out, t, hz, hM'⟩) 0 s (by omega) mem ⟨rfl, hM⟩
    subst hs
    obtain ⟨lin, z, k, ret⟩ := s'
    rfl

/-- `Zlib.decompress` is the members' result, checked for trailing data. -/
theorem decompress_spec (fmt : Fmt) (data : ByteArray) :
    Zlib.decompress (specFmt fmt) data = match specWhole fmt data with
      | .ok (out, t) => if t != data.size then .error .trailingData else .ok out
      | .error e => .error e := by
  cases fmt <;>
    simp only [Zlib.decompress, specFmt, specWhole, decodeAt, gzWhole, bind, Except.bind,
      show (Zlib.Format.raw == Zlib.Format.gzip) = false from rfl,
      show (Zlib.Format.zlib == Zlib.Format.gzip) = false from rfl,
      show (Zlib.Format.gzip == Zlib.Format.gzip) = true from rfl, Bool.false_eq_true, ↓reduceIte, pure,
      Except.pure]
  · rcases rawAt data 0 with e | ⟨out, t⟩ <;> rfl
  · rcases zlibAt data 0 with e | ⟨out, t⟩ <;> rfl
  · rcases gzipAt data 0 with e | ⟨out, t⟩
    · rfl
    · dsimp only
      rcases Zlib.decompress.members data out t data.size with e | ⟨o2, t2⟩ <;> rfl

/-- What `decompress` must return for the spec's result: the output, or
`OutputExceedsMax` where it passes `max`, and an error where the spec errs. -/
def Decompresses (fmt : Fmt) (data : ByteArray) (mx : Nat) (r : ListRes) : Prop :=
  match Zlib.decompress (specFmt fmt) data with
  | .ok out => r = if out.size ≤ mx then .Ok { repr := out.data, used := Int32.ofNat out.size }
      else .Err .OutputExceedsMax
  | .error _ => ∃ e, r = .Err e

theorem first_peak (fmt : Fmt) (data : ByteArray) : runPeak fmt data 0 ≤ specPeak fmt data := by
  cases fmt
  · exact Nat.le_refl _
  · exact Nat.le_refl _
  · exact gzTail_peak data

theorem whole_peak {fmt : Fmt} {data : ByteArray} {r : ByteArray × Nat} (h : specWhole fmt data = .ok r) :
    r.1.size ≤ specPeak fmt data := by
  cases fmt
  · exact Nat.le_of_eq (decodeAt_peak (fmt := .Raw) h).symm
  · exact Nat.le_of_eq (decodeAt_peak (fmt := .Zlib) h).symm
  · exact gzWhole_peak data r h

/-- The members' output is at least the first's. -/
theorem whole_first {fmt : Fmt} {data : ByteArray} {r : ByteArray × Nat} (h : specWhole fmt data = .ok r) :
    ∃ r0, decodeAt (specFmt fmt) data 0 = .ok r0 ∧ r0.1.size ≤ r.1.size := by
  cases fmt
  · exact ⟨r, h, Nat.le_refl _⟩
  · exact ⟨r, h, Nat.le_refl _⟩
  · rcases hg : gzipAt data 0 with e | ⟨out, t⟩ <;> simp only [specWhole, gzWhole, hg, bind, Except.bind] at h
    · cases h
    · exact ⟨(out, t), hg, (members_grow data _ out t r.1 r.2 h).1⟩

/-- An error `decompress` returns for passing the clamped `max` is the one the
spec's result asks for, given room for the output in memory. -/
theorem exceeds {fmt : Fmt} {data : ByteArray} {mx : Nat} {e : «core:deflate/DeflateError»}
    (hb : min (clampMax mx) (specPeak fmt data) < 2 ^ 29)
    (hE : ∀ r, specWhole fmt data = .ok r → clampMax mx < r.1.size ∧ e = .OutputExceedsMax) :
    Decompresses fmt data mx (.Err e) := by
  unfold Decompresses
  rw [decompress_spec]
  rcases hz : specWhole fmt data with e' | ⟨out, t⟩
  · exact ⟨_, rfl⟩
  · obtain ⟨hlt, rfl⟩ := hE _ hz
    have hp := whole_peak hz
    dsimp only at hlt hp
    by_cases ht : t = data.size
    · simp only [ht, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte,
        show ¬ out.size ≤ mx by unfold clampMax at hlt hb; omega]
    · simp only [bne_iff_ne.mpr ht, ↓reduceIte]
      exact ⟨_, rfl⟩

/-- The error `decompress` returns where the first member fails. -/
theorem exceeds_first {fmt : Fmt} {data : ByteArray} {mx : Nat} {e : «core:deflate/DeflateError»}
    (hb : min (clampMax mx) (specPeak fmt data) < 2 ^ 29)
    (hE : ∀ r, decodeAt (specFmt fmt) data 0 = .ok r → clampMax mx < r.1.size ∧ e = .OutputExceedsMax) :
    Decompresses fmt data mx (.Err e) := by
  refine exceeds hb fun r hr => ?_
  obtain ⟨r0, h0, hle⟩ := whole_first hr
  obtain ⟨hlt, he⟩ := hE r0 h0
  exact ⟨Nat.lt_of_lt_of_le hlt hle, he⟩

/-! ## `decompress` -/

/-- From `start`, where `of_bytes` copies the input to the block at `p` of a
heap whose other blocks are `E`, `decompress` returns what the spec asks for
and leaves only the blocks `E`. -/
theorem decompress_after {input : Bytes} {data : ByteArray} (hr : Rep input data) (fmt : Fmt) (mx F : Nat)
    {bs : List Blk} {bins : Nat → List Nat} {fr p : Nat} {E : List (Nat × Nat)} (start mem2 : Mem)
    (hob : «core:linear/core:linear/LinearArray<u8>::of_bytes<core:prelude/bytes.wado/ByteSlice>» (sliceOf input) 0
      (Int32.ofNat data.size) 0 start F = .ok (linAt p data.size, mem2))
    (hH : Heap bs bins fr mem2) (hhold : Holds p data 0 data.size mem2)
    (hin : 0 < data.size → (p, data.size) ∈ mem2.blocks) (hp0 : data.size = 0 → p = 0)
    (hall : ∀ x ∈ mem2.blocks, x = (p, data.size) ∨ x ∈ E) (hp32 : p + data.size < 2 ^ 32)
    (hmx : mx < 2 ^ 31) (hds : fmt = .Gzip → 4 * data.size + 8 < 2 ^ 30)
    (hroom : fr + wide 5800 + 8 * (min (clampMax mx) (specPeak fmt data) + 273) + 1024 < 2 ^ 32)
    (hF16 : 2 ^ 31 + data.size * 16 < F) :
    ∃ r mem', «core:deflate/core:deflate/decompress<&core:prelude/bytes.wado/ByteList>» input fmt (Int32.ofNat mx)
        start F = .ok (r, mem') ∧ (∀ x ∈ mem'.blocks, x ∈ E) ∧ Decompresses fmt data mx r := by
  have h30 := hr.h30
  have hF : 2 ^ 31 + data.size * 8 < F := Nat.lt_of_le_of_lt (by omega) hF16
  have hcm : clampMax mx ≤ mx ∧ clampMax mx + 273 < 2 ^ 31 := by unfold clampMax; omega
  have hb29 : min (clampMax mx) (specPeak fmt data) < 2 ^ 29 := by
    have h8 := Nat.lt_of_le_of_lt (Nat.le_trans (Nat.le_add_left _ _) (Nat.le_add_right _ _)) hroom
    clear hF hF16 hroom h30 hcm
    omega
  obtain ⟨Q, base, mem3, r, mem4, hw, hdw, hpQ, hbase, hpost⟩ := first_member hr fmt mx (specPeak fmt data) F mem2
    hH hhold hin hp0 hall hp32 hmx hds (first_peak fmt data) hroom hF16
  simp only [«core:deflate/core:deflate/decompress<&core:prelude/bytes.wado/ByteList>», input_slice, pure_bind,
    wado_default]
  have hdw' : «core:deflate/core:deflate/InflateStream::decode_whole» (newStream fmt Q (newOut (clampMax mx)))
      (linAt p data.size) 0 mem3 F = .ok (r, mem4) := hdw
  rw [sliceOf_len hr, pure_bind, bind_ok _ _ _ _ _ _ hob, bind_ok _ _ _ _ _ _ hw, bind_ok _ _ _ _ _ _ hdw']
  obtain ⟨r1, z1⟩ := r
  rcases r1 with k | e
  · obtain ⟨out, t, hz, -, hM⟩ := hpost
    dsimp only
    obtain ⟨⟨ex, lin, z, k, ret⟩, mem5, hl, hlp⟩ := loop_reaches (E := E) hr hz hp32 hpQ hcm.2 hbase hds hF _ mem4 hM
    rw [bind_ok _ _ _ _ _ _ hl]
    rcases ex with _ | _ | ex
    · obtain ⟨acc, t', hW, hM'⟩ := hlp
      obtain ⟨hzm, hsm, hom, hbm, Q', P, B, hc, hb, hd⟩ := hM'.dropped hpQ F
      obtain ⟨rfl, rfl, ht', hacc, -, -, -, -, -, -, st, bytes, o, -, -, -, -, hzo, -, -, -, hO⟩ := hM'
      have hpk := whole_peak hW
      have h29 : acc.size < 2 ^ 29 := by dsimp only at hpk; omega
      simp only [show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte, pure_bind,
        TranslatedInflateTableEdge.i32_bne t' data.size (by omega) (by omega)]
      by_cases htn : t' = data.size
      · subst htn
        simp only [ne_eq, not_true_eq_false, decide_false, Bool.false_eq_true, ↓reduceIte]
        rw [hzo, bind_ok _ _ _ _ _ _ (to_list_ok (outWith o bytes acc.size) acc mem5 F rfl (by omega)
          (Nat.lt_of_le_of_lt (show acc.size ≤ 2 ^ 31 + data.size * 8 by omega) hF) (OutG.unshift rfl hO))]
        rw [← hzo]
        simp only [hzm, hsm, hom, hbm, hc, hb, Bool.not_false, ↓reduceIte, Nat.reduceMul]
        refine ⟨_, _, (hd _).choose_spec.1, (hd _).choose_spec.2, ?_⟩
        unfold Decompresses
        rw [decompress_spec, hW]
        simp only [bne_self_eq_false, Bool.false_eq_true, ↓reduceIte, show acc.size ≤ mx by omega]
      · simp only [htn, ne_eq, not_false_eq_true, decide_true, ↓reduceIte]
        simp only [hzm, hsm, hom, hbm, hc, hb, Bool.not_false, ↓reduceIte, Nat.reduceMul]
        refine ⟨_, _, (hd _).choose_spec.1, (hd _).choose_spec.2, ?_⟩
        unfold Decompresses
        rw [decompress_spec, hW]
        simp only [bne_iff_ne.mpr htn, ↓reduceIte]
        exact ⟨_, rfl⟩
    · obtain ⟨⟨e, rfl, hE⟩, hbl⟩ := hlp
      simp only [show ((0 + 1 : Nat) == 1) = true from rfl, ↓reduceIte]
      exact ⟨_, mem5, rfl, hbl, exceeds hb29 hE⟩
    · exact hlp.elim
  · obtain ⟨hE, hzm, hsm, hom, hbm, Q', P, B, hc, hb, hd⟩ := hpost
    dsimp only
    simp only [hzm, hsm, hom, hbm, hc, hb, Bool.not_false, ↓reduceIte, Nat.reduceMul]
    exact ⟨_, _, (hd _).choose_spec.1, (hd _).choose_spec.2, exceeds_first hb29 hE⟩

/-! ## The input's copy -/

/-- From `start`, `of_bytes` copies the input to the block at `p`, on a heap
below `frB` whose blocks besides it are `E`. -/
def Copies (input : Bytes) (data : ByteArray) (start : Mem) (F : Nat) (E : List (Nat × Nat)) (frB : Nat) : Prop :=
  ∃ p mem2 bs bins fr, «core:linear/core:linear/LinearArray<u8>::of_bytes<core:prelude/bytes.wado/ByteSlice>»
      (sliceOf input) 0 (Int32.ofNat data.size) 0 start F = .ok (linAt p data.size, mem2) ∧
    Heap bs bins fr mem2 ∧ fr ≤ frB ∧ Holds p data 0 data.size mem2 ∧
    (0 < data.size → (p, data.size) ∈ mem2.blocks) ∧ (data.size = 0 → p = 0) ∧
    (∀ x ∈ mem2.blocks, x = (p, data.size) ∨ x ∈ E) ∧ p + data.size < 2 ^ 32

/-- The first `realloc` of a fresh instance hands out `n` bytes, or the null
block for none. -/
theorem first_alloc (n F : Nat) (hn : n < 2 ^ 31) (hF : 33 < F) (hroom : 152 + wide n < 2 ^ 32) :
    ∃ p mem1 bs bins fr, Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat 0) (Int32.ofNat 0)
        (Int32.ofNat 16) (Int32.ofNat n) default F = .ok (Wado.cast (UInt32.ofNat p), mem1) ∧
      Heap bs bins fr mem1 ∧ fr ≤ 152 + wide n ∧ p + n < 2 ^ 32 ∧ p + n ≤ mem1.bytes.size ∧
      p + n ≤ mem1.written.size ∧ (0 < n → (p, n) ∈ mem1.blocks) ∧ (n = 0 → p = 0) ∧
      ∀ x ∈ mem1.blocks, x = (p, n) := by
  rw [realloc_first F _ _ _ _]
  by_cases hn0 : n = 0
  · subst hn0
    refine ⟨0, started, [], fun _ => [], 152, realloc_null_ok started F started_heap _ _, started_heap, by omega,
      by decide, Nat.zero_le _, Nat.zero_le _, fun h => absurd h (Nat.lt_irrefl _), fun _ => rfl,
      fun x hx => absurd hx (by simp [started, show (default : Mem).blocks = [] from rfl])⟩
  · obtain ⟨mem1, p, bs, bins, fr, hr, hh, hfr, hbl, -, -, -, -, -, -, -⟩ :=
      realloc_alloc_ok started F n started_heap _ _ (by omega) hn (by simp; omega) hroom
    have hin : (p, n) ∈ mem1.blocks := by rw [hbl]; exact List.mem_cons_self
    have hb := hh.block hin
    exact ⟨p, mem1, bs, bins, fr, hr, hh, hfr, hb.2.2.2, hb.2.2.1, by rw [hh.hwsz]; exact hb.2.2.1,
      fun _ => hin, fun h => absurd h hn0, fun x hx => by
        rw [hbl] at hx
        simpa [started, show (default : Mem).blocks = [] from rfl] using hx⟩

/-- A fresh instance, once `init` has run, copies the input to a heap that holds
nothing else. -/
theorem fresh_copies {input : Bytes} {data : ByteArray} (hr : Rep input data) (F : Nat) (hF : 2 ^ 30 < F) :
    init default F = .ok ((), default) ∧ Copies input data default F [] (data.size + 183) := by
  have h30 := hr.h30
  have hw : wide data.size ≤ data.size + 31 := by unfold wide; omega
  obtain ⟨p, mem1, bs1, bins1, fr1, hR, hH1, hfr1, hp32, hpb, hpw, hpos, hzero, hone⟩ :=
    first_alloc data.size F (by omega) (by omega) (by omega)
  obtain ⟨mem2, hob, hhold, htch, -, -⟩ :=
    of_bytes_ok input data hr.hu hr.hd hr.hsz hr.h30 default mem1 p F hR hp32 hpb hpw (by omega)
  have hH2 : Heap bs1 bins1 fr1 mem2 := by
    by_cases hn0 : data.size = 0
    · exact hH1.untouched (hn0 ▸ htch)
    · exact hH1.touched htch (hpos (by omega)) (Nat.le_refl _) (Nat.le_refl _)
  refine ⟨init_yields F (by omega) default trivial, p, mem2, bs1, bins1, fr1, hob, hH2, by omega, hhold,
    fun h => htch.2.2.1 ▸ hpos h, hzero, fun x hx => .inl (hone x (htch.2.2.1 ▸ hx)), hp32⟩

/-- From `start`, whose `realloc` does what the heap `mem`'s does, `of_bytes`
copies a nonempty input to a new block of the heap. -/
theorem heap_copies {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (start mem : Mem) (F : Nat)
    (hfirst : ReallocsAs start mem F) (h : Heap bs bins fr mem) {input : Bytes} {data : ByteArray}
    (hr : Rep input data) (hpos : 0 < data.size) (hF : 2 ^ 30 < F) (hroom : fr + data.size + 2 ^ 16 < 2 ^ 32) :
    Copies input data start F mem.blocks (fr + data.size + 31) := by
  have h30 := hr.h30
  have hl := h.core.tiles.length
  have h32 := h.core.hfr32
  have hw : wide data.size ≤ data.size + 31 := by unfold wide; omega
  obtain ⟨mem1, p, bs1, bins1, fr1, hR, hH1, hfr1, hbl, -, -, -, -, -, -, -⟩ :=
    realloc_alloc_ok mem F data.size h (Int32.ofNat 0) (Int32.ofNat 16) hpos (by omega) (by omega) (by omega)
  have hin : (p, data.size) ∈ mem1.blocks := by rw [hbl]; exact List.mem_cons_self
  have hb := hH1.block hin
  rw [← hfirst] at hR
  obtain ⟨mem2, hob, hhold, htch, -, -⟩ := of_bytes_ok input data hr.hu hr.hd hr.hsz hr.h30 start mem1 p F hR
    hb.2.2.2 hb.2.2.1 (by rw [hH1.hwsz]; exact hb.2.2.1) (by omega)
  refine ⟨p, mem2, bs1, bins1, fr1, hob, hH1.touched htch hin (Nat.le_refl _) (Nat.le_refl _), by omega, hhold,
    fun _ => htch.2.2.1 ▸ hin, fun h0 => absurd h0 (by omega), fun x hx => ?_, hb.2.2.2⟩
  rw [htch.2.2.1, hbl, List.mem_cons] at hx
  exact hx

/-- `decompress` from `start`, where it copies the input as `Copies` says,
returns what the spec asks for and leaves only the blocks `E`. -/
theorem decompress_copied {input : Bytes} {data : ByteArray} (hr : Rep input data) (fmt : Fmt) (mx F : Nat)
    {E : List (Nat × Nat)} {frB : Nat} (start : Mem) (hc : Copies input data start F E frB)
    (hmx : mx < 2 ^ 31) (hds : fmt = .Gzip → 4 * data.size + 8 < 2 ^ 30)
    (hroom : frB + 8 * min mx (specPeak fmt data) + 2 ^ 15 < 2 ^ 32) (hF16 : 2 ^ 31 + data.size * 16 < F) :
    ∃ r mem', «core:deflate/core:deflate/decompress<&core:prelude/bytes.wado/ByteList>» input fmt (Int32.ofNat mx)
        start F = .ok (r, mem') ∧ (∀ x ∈ mem'.blocks, x ∈ E) ∧ Decompresses fmt data mx r := by
  obtain ⟨p, mem2, bs, bins, fr, hob, hH, hfr, hhold, hin, hp0, hall, hp32⟩ := hc
  -- `omega` exceeds the recursion depth on this one.
  have hcm : min (clampMax mx) (specPeak fmt data) ≤ min mx (specPeak fmt data) := by unfold clampMax; omega
  exact decompress_after hr fmt mx F start mem2 hob hH hhold hin hp0 hall hp32 hmx hds
    (Nat.lt_of_le_of_lt (show _ ≤ frB + 8 * min mx (specPeak fmt data) + 2 ^ 15 by
      rw [show wide 5800 = 5824 from rfl]; omega) hroom) hF16

/-- `decompress`, run after `init` from a fresh instance, returns what
`Zlib.decompress` does, an output past `max` as `OutputExceedsMax`, and an
error where the spec errs, leaving no block in the heap. -/
theorem decompress_eq {input : Bytes} {data : ByteArray} (hr : Rep input data) (fmt : Fmt) (mx F : Nat)
    (hmx : mx < 2 ^ 31) (hds : fmt = .Gzip → 4 * data.size + 8 < 2 ^ 30)
    (hmem : data.size + 8 * min mx (specPeak fmt data) + 2 ^ 16 < 2 ^ 32) (hF : 2 ^ 31 + data.size * 16 < F) :
    ∃ r mem', (init *> «core:deflate/core:deflate/decompress<&core:prelude/bytes.wado/ByteList>» input fmt
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧ mem'.blocks = [] ∧ Decompresses fmt data mx r := by
  have h30 := hr.h30
  obtain ⟨hi, hc⟩ := fresh_copies hr F (Nat.lt_of_le_of_lt (show 2 ^ 30 ≤ 2 ^ 31 + data.size * 16 by omega) hF)
  show ∃ r mem', (init >>= fun _ => _) default F = _ ∧ _
  rw [bind_ok _ _ _ _ _ _ hi]
  obtain ⟨r, mem', h, hbl, hd⟩ := decompress_copied hr fmt mx F default hc hmx hds (by omega) hF
  exact ⟨r, mem', h, nil_of_within hbl, hd⟩

/-- `decompress` of a nonempty input, run from `start`, whose `realloc` does
what the heap `mem`'s does, returns what the spec asks for, given room below
4 GiB for the input beside the heap and the output, leaving no block but those
`mem` held. -/
theorem decompress_from {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (start mem : Mem) (F : Nat)
    (hfirst : ReallocsAs start mem F) (h : Heap bs bins fr mem) {input : Bytes} {data : ByteArray}
    (hr : Rep input data) (hpos : 0 < data.size) (fmt : Fmt) (mx : Nat) (hmx : mx < 2 ^ 31)
    (hds : fmt = .Gzip → 4 * data.size + 8 < 2 ^ 30)
    (hmem : fr + data.size + 8 * min mx (specPeak fmt data) + 2 ^ 16 < 2 ^ 32) (hF : 2 ^ 31 + data.size * 16 < F) :
    ∃ r mem', «core:deflate/core:deflate/decompress<&core:prelude/bytes.wado/ByteList>» input fmt (Int32.ofNat mx)
        start F = .ok (r, mem') ∧ (∀ x ∈ mem'.blocks, x ∈ mem.blocks) ∧ Decompresses fmt data mx r :=
  decompress_copied hr fmt mx F start
    (heap_copies start mem F hfirst h hr hpos (Nat.lt_of_le_of_lt (show 2 ^ 30 ≤ 2 ^ 31 + data.size * 16 by omega) hF)
      (by omega)) hmx hds (by omega) hF

/-! ## `decode` -/

abbrev HdrOpt := «core:prelude/option.wado/Option<core:deflate/GzipHeader>»

abbrev DecRes := «core:prelude/option.wado/Result<core:deflate/Decoded,core:deflate/DeflateError>»

theorem decode_spec (fmt : Zlib.Format) (data : ByteArray) :
    Zlib.decode fmt data = match decodeAt fmt data 0 with
      | .ok (out, t) => .ok (out, data.extract t data.size)
      | .error e => .error e := by
  simp only [Zlib.decode, bind, Except.bind]
  rcases decodeAt fmt data 0 with e | ⟨out, t⟩ <;> rfl

/-- The header `decode` returns: for gzip one whose fields agree with the
spec's, otherwise none. -/
def HeaderOf : Fmt → ByteArray → HdrOpt → Prop
  | .Gzip, data, hdr => ∃ w, hdr = .Some w ∧ ∀ h q, gzipHeader data 0 = .ok (h, q) → HeaderAgrees w h
  | .Raw, _, hdr => hdr = .None
  | .Zlib, _, hdr => hdr = .None

/-- What `decode` of `input`, whose bytes are `data`, must return for the
spec's result: the output, the input after the stream as a view of the input's
last bytes, and the header `HeaderOf` states; an output past `max` as
`OutputExceedsMax`; and an error where the spec errs. -/
def Decodes (fmt : Fmt) (input : Bytes) (data : ByteArray) (mx : Nat) (r : DecRes) : Prop :=
  match Zlib.decode (specFmt fmt) data with
  | .ok (out, rest) => if out.size ≤ mx then ∃ h, r = .Ok {
        output := { repr := out.data, used := Int32.ofNat out.size },
        rest := { repr := input.repr, start := Int32.ofNat (data.size - rest.size), «end» := input.used },
        header := h } ∧ HeaderOf fmt data h
      else r = .Err .OutputExceedsMax
  | .error _ => ∃ e, r = .Err e

/-- The error `decode` returns where the member fails. -/
theorem decode_exceeds {fmt : Fmt} {input : Bytes} {data : ByteArray} {mx : Nat} {e : «core:deflate/DeflateError»}
    (hb : min (clampMax mx) (runPeak fmt data 0) < 2 ^ 29)
    (hE : ∀ r, decodeAt (specFmt fmt) data 0 = .ok r → clampMax mx < r.1.size ∧ e = .OutputExceedsMax) :
    Decodes fmt input data mx (.Err e) := by
  unfold Decodes
  rw [decode_spec]
  rcases hz : decodeAt (specFmt fmt) data 0 with e' | ⟨out, t⟩
  · exact ⟨_, rfl⟩
  · obtain ⟨hlt, rfl⟩ := hE _ hz
    have hp := decodeAt_peak hz
    dsimp only at hlt
    simp only [show ¬ out.size ≤ mx by unfold clampMax at hlt hb; omega, ↓reduceIte]

/-- From `start`, where it copies the input as `Copies` says, `decode` returns
what the spec asks for and leaves only the blocks `E`. -/
theorem decode_copied {input : Bytes} {data : ByteArray} (hr : Rep input data) (fmt : Fmt) (mx F : Nat)
    {E : List (Nat × Nat)} {frB : Nat} (start : Mem) (hc : Copies input data start F E frB)
    (hmx : mx < 2 ^ 31) (hds : fmt = .Gzip → 4 * data.size + 8 < 2 ^ 30)
    (hroom : frB + 8 * min mx (runPeak fmt data 0) + 2 ^ 15 < 2 ^ 32) (hF16 : 2 ^ 31 + data.size * 16 < F) :
    ∃ r mem', «core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>» input fmt (Int32.ofNat mx)
        start F = .ok (r, mem') ∧ (∀ x ∈ mem'.blocks, x ∈ E) ∧ Decodes fmt input data mx r := by
  obtain ⟨p, mem2, bs, bins, fr, hob, hH, hfr, hhold, hin, hp0, hall, hp32⟩ := hc
  have h30 := hr.h30
  have hF : 2 ^ 31 + data.size * 8 < F := Nat.lt_of_le_of_lt (by omega) hF16
  have hcm : min (clampMax mx) (runPeak fmt data 0) ≤ min mx (runPeak fmt data 0) := by unfold clampMax; omega
  have hroom' : fr + wide 5800 + 8 * (min (clampMax mx) (runPeak fmt data 0) + 273) + 1024 < 2 ^ 32 :=
    Nat.lt_of_le_of_lt (show _ ≤ frB + 8 * min mx (runPeak fmt data 0) + 2 ^ 15 by
      rw [show wide 5800 = 5824 from rfl]; omega) hroom
  have hb29 : min (clampMax mx) (runPeak fmt data 0) < 2 ^ 29 := by
    have h8 := Nat.lt_of_le_of_lt (Nat.le_trans (Nat.le_add_left _ _) (Nat.le_add_right _ _)) hroom'
    clear hF hF16 hroom hroom' h30 hcm
    omega
  obtain ⟨Q, base, mem3, r, mem4, hw, hdw, hpQ, -, hpost⟩ := first_member hr fmt mx (runPeak fmt data 0) F mem2
    hH hhold hin hp0 hall hp32 hmx hds (Nat.le_refl _) hroom' hF16
  simp only [«core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>», input_slice, pure_bind,
    wado_default]
  have hdw' : «core:deflate/core:deflate/InflateStream::decode_whole» (newStream fmt Q (newOut (clampMax mx)))
      (linAt p data.size) 0 mem3 F = .ok (r, mem4) := hdw
  rw [sliceOf_len hr, pure_bind, bind_ok _ _ _ _ _ _ hob, bind_ok _ _ _ _ _ _ hw, bind_ok _ _ _ _ _ _ hdw']
  obtain ⟨r1, z1⟩ := r
  rcases r1 with k | e
  · obtain ⟨out, t, hz, hHd, hM⟩ := hpost
    obtain ⟨hzm, hsm, hom, hbm, Q', P, B, hc, hb, hd⟩ := hM.dropped hpQ F
    obtain ⟨-, rfl, ht, hacc, -, -, -, -, -, -, st, bytes, o, -, -, -, -, hzo, -, -, -, hO⟩ := hM
    have hpk := decodeAt_peak hz
    have h29 : out.size < 2 ^ 29 := by omega
    dsimp only
    rw [hzo, bind_ok _ _ _ _ _ _ (to_list_ok (outWith o bytes out.size) out mem4 F rfl (by omega)
      (Nat.lt_of_le_of_lt (show out.size ≤ 2 ^ 31 + data.size * 8 by omega) hF) (OutG.unshift rfl hO)), ← hzo,
      pure_bind, slice_rest hr t ht, pure_bind]
    simp only [hzm, hsm, hom, hbm, hc, hb, Bool.not_false, ↓reduceIte, Nat.reduceMul]
    refine ⟨_, _, (hd _).choose_spec.1, (hd _).choose_spec.2, ?_⟩
    unfold Decodes
    rw [decode_spec, hz]
    simp only [show out.size ≤ mx by unfold clampMax at hacc; omega, ↓reduceIte, ByteArray.size_extract]
    refine ⟨_, by rw [show data.size - (min data.size data.size - t) = t by omega], ?_⟩
    cases fmt
    · rfl
    · rfl
    · exact ⟨_, rfl, fun h q hh => (hHd h q hh).1 rfl⟩
  · obtain ⟨hE, hzm, hsm, hom, hbm, Q', P, B, hc, hb, hd⟩ := hpost
    dsimp only
    simp only [hzm, hsm, hom, hbm, hc, hb, Bool.not_false, ↓reduceIte, Nat.reduceMul]
    exact ⟨_, _, (hd _).choose_spec.1, (hd _).choose_spec.2, decode_exceeds hb29 hE⟩

/-- `decode`, run after `init` from a fresh instance, returns what
`Zlib.decode` does, as `Decodes` says, leaving no block in the heap. -/
theorem decode_eq {input : Bytes} {data : ByteArray} (hr : Rep input data) (fmt : Fmt) (mx F : Nat)
    (hmx : mx < 2 ^ 31) (hds : fmt = .Gzip → 4 * data.size + 8 < 2 ^ 30)
    (hmem : data.size + 8 * min mx (runPeak fmt data 0) + 2 ^ 16 < 2 ^ 32) (hF : 2 ^ 31 + data.size * 16 < F) :
    ∃ r mem', (init *> «core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>» input fmt
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧ mem'.blocks = [] ∧ Decodes fmt input data mx r := by
  have h30 := hr.h30
  obtain ⟨hi, hc⟩ := fresh_copies hr F (Nat.lt_of_le_of_lt (show 2 ^ 30 ≤ 2 ^ 31 + data.size * 16 by omega) hF)
  show ∃ r mem', (init >>= fun _ => _) default F = _ ∧ _
  rw [bind_ok _ _ _ _ _ _ hi]
  obtain ⟨r, mem', h, hbl, hd⟩ := decode_copied hr fmt mx F default hc hmx hds (by omega) hF
  exact ⟨r, mem', h, nil_of_within hbl, hd⟩

/-- `decode` of a nonempty input, run from `start`, whose `realloc` does what
the heap `mem`'s does, returns what the spec asks for, given room below 4 GiB
for the input beside the heap and the output, leaving no block but those `mem`
held. -/
theorem decode_from {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (start mem : Mem) (F : Nat)
    (hfirst : ReallocsAs start mem F) (h : Heap bs bins fr mem) {input : Bytes} {data : ByteArray}
    (hr : Rep input data) (hpos : 0 < data.size) (fmt : Fmt) (mx : Nat) (hmx : mx < 2 ^ 31)
    (hds : fmt = .Gzip → 4 * data.size + 8 < 2 ^ 30)
    (hmem : fr + data.size + 8 * min mx (runPeak fmt data 0) + 2 ^ 16 < 2 ^ 32) (hF : 2 ^ 31 + data.size * 16 < F) :
    ∃ r mem', «core:deflate/core:deflate/decode<&core:prelude/bytes.wado/ByteList>» input fmt (Int32.ofNat mx)
        start F = .ok (r, mem') ∧ (∀ x ∈ mem'.blocks, x ∈ mem.blocks) ∧ Decodes fmt input data mx r :=
  decode_copied hr fmt mx F start
    (heap_copies start mem F hfirst h hr hpos (Nat.lt_of_le_of_lt (show 2 ^ 30 ≤ 2 ^ 31 + data.size * 16 by omega) hF)
      (by omega)) hmx hds (by omega) hF

end TranslatedDecompress
