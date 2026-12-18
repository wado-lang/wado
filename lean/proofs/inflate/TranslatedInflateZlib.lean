import TranslatedInflateBlocks
import TranslatedInflateCopy
import TranslatedCrc32
import TranslatedAdler32

/-!
# `decompress` of a zlib stream equals `Zlib.decompress .zlib`
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes TranslatedAllocator TranslatedInflateReserve
  TranslatedInflateGrow TranslatedInflateBlocks TranslatedInflateCopy Zlib.Fuel

namespace TranslatedInflateZlib

abbrev Bytes := «core:prelude/list.wado/List<u8>»
abbrev Lin := «core:linear/LinearArray<u8>»

/-- The linear array of `n` bytes at `p`. -/
abbrev linAt (p n : Nat) : Lin :=
  { block := { ptr := Int32.ofNat p, bytes := Int32.ofNat n }, len := Int32.ofNat n }

/-- `init` reads every global and writes nothing. -/
theorem init_yields (F : Nat) (hF : 256 < F) : Yields F init () := by
  simp only [init, «core:zlib/ENOUGH», «core:zlib/$init$ENOUGH», «core:zlib/ENOUGH_LENS», «core:zlib/ENOUGH_DISTS»,
    «core:zlib/INFLATE_ORDER», «core:zlib/$init$INFLATE_ORDER», «core:zlib/CRC_TABLE», «core:zlib/$init$CRC_TABLE»,
    «core:zlib/LENGTH_EXTRA», «core:zlib/$init$LENGTH_EXTRA», «core:zlib/DIST_EXTRA», «core:zlib/$init$DIST_EXTRA»,
    «core:zlib/LENGTH_BASE», «core:zlib/$init$LENGTH_BASE», «core:zlib/DIST_BASE», «core:zlib/$init$DIST_BASE»,
    «core:zlib/BL_ORDER», «core:zlib/$init$BL_ORDER»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2503>>::from»,
    Builtin.array_len, pure_bind]
  exact Yields.bind (TranslatedCrc32.table_yields F hF _) (Yields.pure _ _ _)

/-- Dropping a block the heap owns, or the null one, keeps `Heap` and every
other block. -/
theorem drop_ok {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mem : Mem) (F P B : Nat)
    (h : Heap bs bins fr mem) (ho : Owns mem P B) :
    ∃ mem' bs' bins', «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat P, bytes := Int32.ofNat B } mem F = .ok ((), mem') ∧ Heap bs' bins' fr mem' ∧
      ∀ x ∈ mem.blocks, x.1 ≠ P → x ∈ mem'.blocks := by
  simp only [«core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop», «core:linear/ALIGN», pure_bind]
  rcases ho with hb | ⟨rfl, rfl⟩
  · obtain ⟨mem', bs', bins', hr, hh, hbl, -⟩ := realloc_free_ok mem F P B h hb (Int32.ofNat B) 16
    refine ⟨mem', bs', bins', ?_, hh, fun x hx hxP => ?_⟩
    · simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hr, pure, StateT.pure, ReaderT.pure, Except.pure]
    · rw [hbl, List.mem_filter]
      exact ⟨hx, by simpa using hxP⟩
  · refine ⟨mem, bs, bins, ?_, h, fun x hx _ => hx⟩
    simp only [bind, StateT.bind, ReaderT.bind, Except.bind, show Int32.ofNat 0 = 0 from rfl,
      realloc_null_ok mem F h, pure, StateT.pure, ReaderT.pure, Except.pure]

/-- The output `Output::new` makes: no block yet, and `max` as given. -/
def newOut (mx : Nat) : Output :=
  { bytes := { block := { ptr := 0, bytes := 0 }, len := 0 }, start := 0, len := 0, max := Int32.ofNat mx,
    window := 32768 }

/-- The `max` `Output::new` keeps: room for a symbol past it under `i32::MAX`. -/
def clampMax (mx : Nat) : Nat := min mx (2147483647 - (258 + 15))

theorem new_yields {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mx F : Nat) (hmx : mx < 2 ^ 31) :
    Yields F («core:zlib/core:zlib/Output::new» (Int32.ofNat mx)) (newOut (clampMax mx)) (Heap bs bins fr) := by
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
  simp (disch := omega) only [«core:zlib/core:zlib/Output::new», «core:zlib/core:zlib/Output::new$unchecked»,
    «core:zlib/SYMBOL_ROOM», «core:zlib/WINDOW»,
    «core:linear/core:linear/LinearArray<u8>::filled», «core:linear/core:linear/LinearArray<u8>::filled$unchecked»,
    «core:linear/core:linear/LinearArray<u8>::unwritten$unchecked», «core:linear/ALIGN», Builtin.size_of,
    show Bits.width UInt8 = 1 from rfl, hdiv, i32_lit, i32_le, i32_sub, i32_add, i32_mul,
    GE.ge, Nat.zero_le, decide_true, Bool.true_and, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind,
    bind_assoc, Nat.zero_mul, beq_self_eq_true, hmin]
  simp only [bind, StateT.bind, ReaderT.bind, Except.bind, hr, pure, StateT.pure, ReaderT.pure, Except.pure]
  rfl

/-- The slice `as_byte_slice` makes of a list. -/
def sliceOf (input : Bytes) : «core:prelude/slice.wado/Slice<u8>» := { repr := input.repr, start := 0, «end» := input.used }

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

/-! ## Reading the header and the trailer -/

/-- A translated byte list or string, by its `repr` and `used`, holds the
bytes `d`. -/
structure HoldsBytes (repr : Array UInt8) (used : Int32) (d : ByteArray) : Prop where
  hu : used = Int32.ofNat d.size
  hsz : d.size ≤ repr.size
  hd : ∀ k < d.size, repr[k]! = d[k]!

/-- `input` holds `data`, fewer than `2^30` bytes. -/
structure Rep (input : Bytes) (data : ByteArray) : Prop extends HoldsBytes input.repr input.used data where
  h30 : data.size < 2 ^ 30

theorem slice_len {input : Bytes} {data : ByteArray} (hr : Rep input data) :
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len» (sliceOf input) =
      pure (Int32.ofNat data.size) := by
  simp only [«core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len», sliceOf, hr.hu]
  rw [show (Int32.ofNat data.size - 0) = Int32.ofNat data.size from Int32.sub_zero _]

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

theorem slice_at {input : Bytes} {data : ByteArray} (hr : Rep input data) (k : Nat) (hk : k < data.size) :
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
      (sliceOf input) (Int32.ofNat k) = pure data[k]! := by
  have h30 := hr.h30
  have hsz := hr.hsz
  simp (disch := omega) only [
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len», sliceOf, hr.hu, i32_lit, i32_sub, i32_le,
    i32_lt, i32_add, Nat.sub_zero, Nat.zero_add, Nat.zero_le, hk, decide_true, Bool.true_and, Bool.not_true,
    Bool.false_eq_true, ↓reduceIte, pure_bind]
  rw [← hr.hd k hk]
  exact get_u8 input.repr k (by omega) (by omega)

theorem u8_and_15 (x : UInt8) : (x &&& 15 != 8) = !decide (x.toNat % 16 = 8) := by
  have : (x &&& 15).toNat = x.toNat % 16 := by
    rw [UInt8.toNat_and, show (15 : UInt8).toNat = 2 ^ 4 - 1 from rfl, Nat.and_two_pow_sub_one_eq_mod]
  by_cases h : x.toNat % 16 = 8
  · have e : x &&& 15 = 8 := UInt8.toNat_inj.mp (by rw [this, h]; rfl)
    simp [e, h]
  · have e : x &&& 15 ≠ 8 := fun e => h (by rw [← this, e]; rfl)
    simp [e, h]

theorem u8_and_32 (x : UInt8) : (x &&& 32 != 0) = !decide (x.toNat &&& 32 = 0) := by
  have : (x &&& 32).toNat = x.toNat &&& 32 := UInt8.toNat_and _ _
  by_cases h : x.toNat &&& 32 = 0
  · have e : x &&& 32 = 0 := UInt8.toNat_inj.mp (by rw [this, h]; rfl)
    simp [e, h]
  · have e : x &&& 32 ≠ 0 := fun e => h (by rw [← this, e]; rfl)
    simp [e, h]

/-- The trailer's four bytes, most significant first. -/
theorem be32 (a b c d : UInt8) :
    ((Wado.cast a : UInt32) <<< 24 ||| (Wado.cast b : UInt32) <<< 16 ||| (Wado.cast c : UInt32) <<< 8 |||
      (Wado.cast d : UInt32)) = UInt32.ofNat (((a.toNat * 256 + b.toNat) * 256 + c.toNat) * 256 + d.toNat) := by
  have ha := UInt8.toNat_lt a
  have hb := UInt8.toNat_lt b
  have hc := UInt8.toNat_lt c
  have hd := UInt8.toNat_lt d
  apply UInt32.toNat_inj.mp
  simp only [cast_u8_u32, UInt32.toNat_or, UInt32.toNat_shiftLeft, UInt8.toNat_toUInt32, UInt32.toNat_ofNat',
    show UInt32.toNat 24 % 32 = 24 from rfl, show UInt32.toNat 16 % 32 = 16 from rfl,
    show UInt32.toNat 8 % 32 = 8 from rfl, Nat.shiftLeft_eq]
  rw [Nat.mod_eq_of_lt (show a.toNat * 2 ^ 24 < 2 ^ 32 by omega),
    Nat.mod_eq_of_lt (show b.toNat * 2 ^ 16 < 2 ^ 32 by omega), Nat.mod_eq_of_lt (show c.toNat * 2 ^ 8 < 2 ^ 32 by omega),
    Nat.mul_comm a.toNat, ← Nat.two_pow_add_eq_or_of_lt (show b.toNat * 2 ^ 16 < 2 ^ 24 by omega),
    show 2 ^ 24 * a.toNat + b.toNat * 2 ^ 16 = 2 ^ 16 * (a.toNat * 2 ^ 8 + b.toNat) by omega,
    ← Nat.two_pow_add_eq_or_of_lt (show c.toNat * 2 ^ 8 < 2 ^ 16 by omega),
    show 2 ^ 16 * (a.toNat * 2 ^ 8 + b.toNat) + c.toNat * 2 ^ 8
      = 2 ^ 8 * ((a.toNat * 2 ^ 8 + b.toNat) * 2 ^ 8 + c.toNat) by omega,
    ← Nat.two_pow_add_eq_or_of_lt hd]
  omega

/-! ## The spec's zlib stream -/

/-- RFC 1950's header checks, on `CMF` and `FLG`. -/
def HdrOk (c f : Nat) : Prop := c % 16 = 8 ∧ ¬ c / 16 > 7 ∧ (c * 256 + f) % 31 = 0 ∧ f &&& 32 = 0

theorem zlibAt_bad (data : ByteArray) (h2 : 2 ≤ data.size) (h : ¬ HdrOk data[0]!.toNat data[1]!.toNat) (r) :
    zlibAt data 0 ≠ .ok r := by
  simp only [zlibAt, byteAt, show 0 < data.size by omega, show 0 + 1 < data.size by omega, dite_true,
    getElem!_pos data 0 (by omega), getElem!_pos data 1 (by omega)] at h ⊢
  generalize data[0].toNat = c at h ⊢
  generalize data[1].toNat = f at h ⊢
  unfold HdrOk at h
  by_cases h1 : c % 16 = 8 <;> by_cases h2 : c / 16 > 7 <;> by_cases h3 : (c * 256 + f) % 31 = 0 <;>
    by_cases h4 : f &&& 32 = 0 <;> simp_all [bind, Except.bind, throw, throwThe, MonadExceptOf.throw]
  all_goals split <;> simp

theorem zlibAt_good (data : ByteArray) (h2 : 2 ≤ data.size) (h : HdrOk data[0]!.toNat data[1]!.toNat) :
    zlibAt data 0 = (do
      let (out, trailer) ← rawAt data 2 (2 ^ (data[0]!.toNat / 16 + 8))
      if (← u32be data trailer) != adler32 out then throw .checksumMismatch
      return (out, trailer + 4)) := by
  obtain ⟨h1, h2', h3, h4⟩ := h
  simp only [zlibAt, byteAt, show 0 < data.size by omega, show 0 + 1 < data.size by omega, dite_true,
    getElem!_pos data 0 (by omega), getElem!_pos data 1 (by omega)] at h1 h2' h3 h4 ⊢
  simp only [h1, h2', h3, h4, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte, bind, Except.bind, Nat.zero_add]

/-- The number RFC 1950 stores at `t`, most significant byte first. -/
def u32v (data : ByteArray) (t : Nat) : Nat :=
  ((data[t]!.toNat * 256 + data[t + 1]!.toNat) * 256 + data[t + 2]!.toNat) * 256 + data[t + 3]!.toNat

theorem u32be_ok (data : ByteArray) (t : Nat) (h : t + 4 ≤ data.size) :
    u32be data t = .ok (UInt32.ofNat (u32v data t)) := by
  simp only [u32be, u32v, byteAt, Std.Legacy.Range.forIn_eq_forIn_range', Std.Legacy.Range.size, List.range',
    List.forIn_cons, List.forIn_nil, Nat.zero_mul, Nat.zero_add, Nat.add_zero, show t < data.size by omega,
    show t + 1 < data.size by omega, show t + (1 + 1) < data.size by omega,
    show t + (1 + 1 + 1) < data.size by omega, dite_true, getElem!_pos data t (by omega),
    getElem!_pos data (t + 1) (by omega), getElem!_pos data (t + 2) (by omega), getElem!_pos data (t + 3) (by omega)]
  rfl

theorem u32be_short (data : ByteArray) (t : Nat) (h : data.size < t + 4) (v) : u32be data t ≠ .ok v := by
  have : ¬ t < data.size ∨ (t < data.size ∧ ¬ t + 1 < data.size) ∨ (t + 1 < data.size ∧ ¬ t + (1 + 1) < data.size) ∨
      (t + (1 + 1) < data.size ∧ ¬ t + (1 + 1 + 1) < data.size) := by omega
  simp only [u32be, byteAt, Std.Legacy.Range.forIn_eq_forIn_range', Std.Legacy.Range.size, List.range',
    List.forIn_cons]
  rcases this with h0 | ⟨h0, h1⟩ | ⟨h0, h1⟩ | ⟨h0, h1⟩
  · simp [h0, bind, Except.bind]
  · simp [h0, h1, bind, Except.bind, pure, Except.pure]
  · simp [h0, h1, show t < data.size by omega, bind, Except.bind, pure, Except.pure]
  · simp [h0, h1, show t < data.size by omega, show t + 1 < data.size by omega, bind, Except.bind, pure, Except.pure]

/-- The spec's zlib stream past a good header: the blocks from byte 2, then
the trailer. -/
theorem zlibAt_run (data : ByteArray) (h2 : 2 ≤ data.size) (h : HdrOk data[0]!.toNat data[1]!.toNat) :
    zlibAt data 0 = (do
      let ((), st) ← blocks (data.size * 8 + 1) ⟨data, 2 ^ (data[0]!.toNat / 16 + 8)⟩ ⟨2 * 8, .empty⟩
      if (← u32be data ((st.pos + 7) / 8)) != adler32 st.out then throw .checksumMismatch
      return (st.out, (st.pos + 7) / 8 + 4)) := by
  rw [zlibAt_good data h2 h]
  simp only [rawAt, inflateAt, ReaderT.run, StateT.run, bind, Except.bind, pure, Except.pure]
  rcases blocks (data.size * 8 + 1) ⟨data, 2 ^ (data[0]!.toNat / 16 + 8)⟩ ⟨2 * 8, .empty⟩ with e | ⟨⟨⟩, st⟩ <;> rfl

/-- What `zlibAt` returns ends where its blocks do. -/
theorem zlibAt_blocks (data : ByteArray) (h2 : 2 ≤ data.size) (h : HdrOk data[0]!.toNat data[1]!.toNat)
    (r : ByteArray × Nat) (hz : zlibAt data 0 = .ok r) :
    ∃ st, blocks (data.size * 8 + 1) ⟨data, 2 ^ (data[0]!.toNat / 16 + 8)⟩ ⟨2 * 8, .empty⟩ = .ok ((), st) ∧
      st.out = r.1 := by
  rw [zlibAt_run data h2 h] at hz
  rcases hR : blocks (data.size * 8 + 1) ⟨data, 2 ^ (data[0]!.toNat / 16 + 8)⟩ ⟨2 * 8, .empty⟩ with err | ⟨⟨⟩, st⟩
  · rw [hR] at hz; cases hz
  · rw [hR] at hz
    simp only [bind, Except.bind] at hz
    rcases hu : u32be data ((st.pos + 7) / 8) with _ | v <;> simp only [hu] at hz
    · cases hz
    · split at hz
      · cases hz
      · cases hz
        exact ⟨st, rfl, rfl⟩

/-- A bound on the output decoding `data` passes through: what the member's
spec result `M` holds where it succeeds, or else 258 bytes per bit of input. -/
def peakOf (M : Except Error (ByteArray × Nat)) (data : ByteArray) : Nat :=
  match M with
  | .ok (out, _) => out.size
  | .error _ => 258 * (data.size * 8)

abbrev peak (data : ByteArray) : Nat := peakOf (zlibAt data 0) data

theorem capOk_peak (data : ByteArray) (s : Nat) {M : Except Error (ByteArray × Nat)}
    {R : Except Error (Unit × Zlib.State)} (h : ∀ r, M = .ok r → ∃ st, R = .ok ((), st) ∧ st.out = r.1) :
    TranslatedInflateFast.CapOk R s (s + peakOf M data) data := by
  rcases hz : M with e | ⟨out, t⟩
  · exact .inr (by simp only [peakOf, Nat.le_refl])
  · obtain ⟨st, hst, heq⟩ := h _ hz
    exact .inl ⟨st, hst, by simp only [peakOf, heq, Nat.le_refl]⟩

/-! ## The checksum over the output -/

/-- `lowered` views the array through a new live cell. -/
theorem lowered_eq (a : Arr) (mem : Mem) (F : Nat) :
    «core:linear/&core:linear/LinearArray<u8>^core:linear/ListArg<T#core:linear/463>::lowered» a mem F =
      .ok ({ ptr := a.block.ptr, len := a.len, owned_bytes := 0, released := ⟨mem.cells.size⟩, owner := .Some a },
        { mem with cells := mem.cells.push 0 }) := by
  simp only [«core:linear/&core:linear/LinearArray<u8>^core:linear/ListArg<T#core:linear/463>::lowered»,
    «core:linear/core:linear/view_of<u8>», «core:prelude/shared.wado/Shared<bool>::new», shared_new, bind,
    StateT.bind, ReaderT.bind, Except.bind, get, getThe, MonadStateOf.get, StateT.get, set, MonadStateOf.set,
    StateT.set, pure, StateT.pure, ReaderT.pure, Except.pure]
  rfl

/-- Dropping a view that owns no bytes releases its cell. -/
theorem drop_view_eq (v : «core:linear/ListView<u8>») (mem : Mem) (F : Nat) (hv : v.owned_bytes = 0)
    (hc : v.released.id < mem.cells.size) :
    «$drop$core:linear/ListView<u8>» v mem F = .ok ((), { mem with cells := mem.cells.set! v.released.id 1 }) := by
  simp only [«$drop$core:linear/ListView<u8>», «core:linear/core:linear/ListView<u8>^core:prelude/traits.wado/Drop::drop»,
    shared_set, hv, show decide ((0 : Int32) > 0) = false from rfl, Bool.false_eq_true, ↓reduceIte, hc, bind,
    StateT.bind, ReaderT.bind, Except.bind, get, getThe, MonadStateOf.get, StateT.get, set, MonadStateOf.set,
    StateT.set, pure, StateT.pure, ReaderT.pure, Except.pure]
  rfl

/-! ## `zlib_at` -/

theorem OutG.mono {base base' s : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (hb : base ≤ base') (h : OutG base s pre S Fr bytes out mem) :
    OutG base' s pre S Fr bytes out mem := by
  obtain ⟨P, B, cap, h1, h2, h3, h4, h5, h6, ⟨hb1, hb2, hb3, hF, hp, hO, hS, bs, bins, fr, k, hh, hfr, hk⟩, hH⟩ := h
  exact ⟨P, B, cap, h1, h2, h3, h4, h5, h6, ⟨hb1, hb2, hb3, hF, hp, hO, hS, bs, bins, fr, k, hh, by omega, hk⟩, hH⟩

/-- The output's array and the heap around it read no cell. -/
theorem OutG.recell {base s : Nat} {pre : ByteArray} {S : List (Nat × Nat)} {data : ByteArray} {P n : Nat}
    {bytes : Arr} {out : ByteArray} {mem : Mem} (h : OutG base s pre S (Holds P data 0 n) bytes out mem)
    (c : Array Int) : OutG base s pre S (Holds P data 0 n) bytes out { mem with cells := c } := by
  obtain ⟨P, B, cap, h1, h2, h3, h4, h5, h6, ⟨hb1, hb2, hb3, hF, hp, hO, hS, bs, bins, fr, k, hh, hfr, hk⟩, hH⟩ := h
  exact ⟨P, B, cap, h1, h2, h3, h4, h5, h6, ⟨hb1, hb2, hb3, hF, hp, hO, hS, bs, bins, fr, k,
    ⟨hh.core, hh.hoff, hh.hfr, hh.hsz, hh.hpage, hh.hwsz, hh.req, hh.live⟩, hfr, hk⟩, hH⟩

abbrev ZRes := «core:prelude/option.wado/Result<i32,core:zlib/ZlibError>» × Output

/-- A member decoder that returned `k` and `o` for the member whose spec result
is `R`, from the input `data` in the block at `Pi`: the spec's output and the
index past the trailer, within `max`. -/
def MemberOk (R : Except Error (ByteArray × Nat)) (data : ByteArray) (Pi mx base : Nat) (k : Int32) (o : Output)
    (mem : Mem) : Prop :=
  ∃ out t, R = .ok (out, t) ∧ k = Int32.ofNat t ∧ out.size ≤ mx ∧
    o.len = Int32.ofNat out.size ∧ OutG base 0 .empty [(Pi, data.size)] (Holds Pi data 0 data.size) o.bytes out mem

/-- A member decoder that failed with `e`: `OutputExceedsMax` where the spec
succeeds. The output's array holds what was decoded. -/
def MemberErr (R : Except Error (ByteArray × Nat)) (data : ByteArray) (Pi mx base : Nat) (e : «core:zlib/ZlibError»)
    (o : Output) (mem : Mem) : Prop :=
  (∀ r, R = .ok r → mx < r.1.size ∧ e = .OutputExceedsMax) ∧
    ∃ out, OutG base 0 .empty [(Pi, data.size)] (Holds Pi data 0 data.size) o.bytes out mem

/-- What `zlib_at` returns for the zlib stream at the start of `data`. -/
def ZPost (data : ByteArray) (Pi mx base : Nat) : ZRes → Mem → Prop
  | (.Ok k, o), mem => MemberOk (zlibAt data 0) data Pi mx base k o mem
  | (.Err e, o), mem => MemberErr (zlibAt data 0) data Pi mx base e o mem

/-- `zlib_at` decodes the zlib stream at the start of the input as `zlibAt`
does, into a fresh output. -/
theorem zlib_at_reaches (inp : Bytes) (data : ByteArray) (hr : Rep inp data) (linear : Lin) (Pi mx base F : Nat)
    (hlb : linear.block.ptr = Int32.ofNat Pi) (hll : linear.len = Int32.ofNat data.size) (h6 : 6 ≤ data.size)
    (hPi : Pi + data.size < 2 ^ 32) (hmx : mx + 273 < 2 ^ 31)
    (hmem : base + wide 5800 + 8 * (min mx (peak data) + 273) + 1024 < 2 ^ 32)
    (hF : 2 ^ 28 < F) (hFd : data.size * 8 + 2 ^ 16 < F) :
    Reaches F («core:zlib/zlib_at» (sliceOf inp) linear 0 (newOut mx))
      (OutG base 0 .empty [(Pi, data.size)] (Holds Pi data 0 data.size) (newOut mx).bytes .empty)
      (ZPost data Pi mx (base + wide 5800)) := by
  intro mem hO
  have h30 := hr.h30
  -- `omega` exceeds the recursion depth on this one.
  have hroom : base + 2 * 0 + 1024 + wide 5800 < 2 ^ 32 := Nat.lt_of_le_of_lt (by omega) hmem
  have hds : data.size < 2 ^ 31 := by omega
  have hst : 2 ≤ data.size := by omega
  have hc := UInt8.toNat_lt data[0]!
  have hf := UInt8.toNat_lt data[1]!
  have hshort : decide (Int32.ofNat data.size - 0 < 6) = false := by
    simp only [decide_eq_false_iff_not]
    rw [Int32.sub_zero, show (6 : Int32) = Int32.ofNat 6 from rfl, i32_lt _ _ (by omega) (by omega)]
    omega
  have hc0 :
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
        (sliceOf inp) 0 = pure data[0]! := slice_at hr 0 (by omega)
  have hc1 :
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>^core:prelude/traits.wado/IndexValue<i32>::index_value»
        (sliceOf inp) (0 + 1) = pure data[1]! := slice_at hr 1 (by omega)
  have hrem : (WDiv.rem ((Wado.cast (data[0]! : UInt8) : Int32) * (256 : Int32) +
      (Wado.cast (data[1]! : UInt8) : Int32)) (31 : Int32) : M Int32) =
      pure (Int32.ofNat ((data[0]!.toNat * 256 + data[1]!.toNat) % 31)) := by
    rw [cast_u8_i32, cast_u8_i32, show (256 : Int32) = Int32.ofNat 256 from rfl, i32_mul, i32_add,
      show (31 : Int32) = Int32.ofNat 31 from rfl, i32_rem _ _ (by omega) (by omega) (by omega)]
  have hbad : ∀ x, x < 31 → (Int32.ofNat x != 0) = !decide (x = 0) := fun x hx => by
    rw [show (0 : Int32) = Int32.ofNat 0 from rfl, TranslatedInflateTableEdge.i32_bne _ _ (by omega) (by omega)]
    simp
  have hci : (Wado.cast (data[0]! : UInt8) : Int32) >>> (4 : Int32) = Int32.ofNat (data[0]!.toNat / 16) := by
    rw [cast_u8_i32, show (4 : Int32) = Int32.ofNat 4 from rfl, i32_shr _ _ (by omega) (by omega)]
  have hgt : decide (Int32.ofNat (data[0]!.toNat / 16) > (7 : Int32)) = decide (data[0]!.toNat / 16 > 7) := by
    simp only [GT.gt, decide_eq_decide]
    rw [show (7 : Int32) = Int32.ofNat 7 from rfl, i32_lt _ _ (by omega) (by omega)]
  simp only [«core:zlib/zlib_at», slice_len hr, pure_bind]
  simp only [hshort, Bool.false_eq_true, ↓reduceIte, hc0, hc1, pure_bind, hrem, hbad _ (Nat.mod_lt _ (by omega)),
    u8_and_15, hci, hgt, u8_and_32]
  have hO' := OutG.mono (show base ≤ base + wide 5800 by omega) hO
  by_cases hh : HdrOk data[0]!.toNat data[1]!.toNat
  · obtain ⟨h1, h2, h3, h4⟩ := hh
    have hz := zlibAt_run data (by omega) ⟨h1, h2, h3, h4⟩
    have hzb := zlibAt_blocks data (by omega) ⟨h1, h2, h3, h4⟩
    have hc := capOk_peak data 0 hzb
    rw [Nat.zero_add] at hc
    have hw15 := Nat.pow_le_pow_right (n := 2) (by decide) (show data[0]!.toNat / 16 + 8 ≤ 15 by omega)
    have hwin : (1 : Int32) <<< (Int32.ofNat (data[0]!.toNat / 16) + 8) =
        Int32.ofNat (2 ^ (data[0]!.toNat / 16 + 8)) := by
      rw [show (8 : Int32) = Int32.ofNat 8 from rfl, i32_add, show (1 : Int32) = Int32.ofNat 1 from rfl,
        TranslatedInflateTableRun.i32_shl _ _ (by omega), Nat.one_mul]
    have hlinlen : «core:linear/core:linear/LinearArray<u8>::len» linear = pure (Int32.ofNat data.size) := by
      simp only [«core:linear/core:linear/LinearArray<u8>::len», hll]
    simp only [h1, h2, h3, h4, decide_true, decide_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte, hwin,
      hlinlen, pure_bind, show (0 : Int32) + 2 = Int32.ofNat 2 from rfl]
    rw [i32_sub _ _ (by omega)]
    generalize hw : 2 ^ (data[0]!.toNat / 16 + 8) = w at hz hzb hw15 hc
    refine (?_ : Reaches F _ (OutG base 0 .empty [(Pi, data.size)] (Holds Pi data 0 data.size) (newOut mx).bytes .empty) _)
      mem hO
    have oq : Outq { newOut mx with window := Int32.ofNat w, start := (newOut mx).len } .empty 0 mx w :=
      ⟨rfl, Nat.le_refl _, rfl, rfl, by omega, by omega⟩
    have hB0 : (newOut mx).bytes.block.bytes = Int32.ofNat 0 := rfl
    have hl0 : ({ newOut mx with window := Int32.ofNat w } : Output).len = Int32.ofNat 0 := rfl
    have hraw := raw_runs linear data Pi data.size 2 { newOut mx with window := Int32.ofNat w } (newOut mx).bytes
      base 0 mx (peak data) w F 0 .empty hlb hll (Nat.le_refl _) hPi hds hst hl0 rfl oq (Nat.zero_le _) hB0 hroom hmem
      (Nat.lt_of_le_of_lt (by decide) hF) hFd hc
    refine Reaches.bind hraw ?_
    rintro ⟨r, o2⟩
    rcases r with k | e
    · intro m hD
      obtain ⟨pos, out, bytes, hR, hpos, hs, rfl, rfl, hO2⟩ := hD
      have h16 := ((blocks_within (data.size * 8 + 1) ⟨data, w⟩ ⟨2 * 8, .empty⟩
        (by unfold left; dsimp only; omega)).2 () ⟨pos, out⟩ hR).1
      dsimp only at h16
      have hk : Int32.ofNat 2 + Int32.ofNat ((pos + 7) / 8 - 2) = Int32.ofNat ((pos + 7) / 8) := by
        rw [i32_add]; congr 1; omega
      have hzo := hz
      rw [hR] at hzo
      simp only [bind, Except.bind] at hzo
      dsimp only
      rw [hk]
      have ht2 : 2 ≤ (pos + 7) / 8 := by omega
      have htn : (pos + 7) / 8 ≤ data.size := by omega
      generalize (pos + 7) / 8 = t at ht2 htn hzo ⊢
      have htr : decide (Int32.ofNat t + 4 > Int32.ofNat data.size) = decide (data.size < t + 4) := by
        simp only [GT.gt, decide_eq_decide]
        rw [show (4 : Int32) = Int32.ofNat 4 from rfl, i32_add, i32_lt _ _ (by omega) (by omega)]
      rw [htr]
      by_cases h4t : data.size < t + 4
      · simp only [h4t, decide_true, ↓reduceIte]
        refine ⟨_, m, rfl, fun r hzr => ?_, out, hO2⟩
        rw [hzo] at hzr
        rcases hu : u32be data t with _ | v
        · rw [hu] at hzr; cases hzr
        · exact absurd hu (u32be_short data t h4t v)
      · simp only [h4t, decide_false, Bool.false_eq_true, ↓reduceIte, «core:zlib/adler32_init», pure_bind, outWith]
        have hsub : Int32.ofNat (0 + out.size) - (newOut mx).len = Int32.ofNat out.size := by
          rw [show (newOut mx).len = Int32.ofNat 0 from rfl, i32_sub _ _ (Nat.zero_le _), Nat.sub_zero,
            Nat.zero_add]
        have hi1 : Int32.ofNat t + 1 = Int32.ofNat (t + 1) := i32_add t 1
        have hi2 : Int32.ofNat t + 2 = Int32.ofNat (t + 2) := i32_add t 2
        have hi3 : Int32.ofNat t + 3 = Int32.ofNat (t + 3) := i32_add t 3
        have hi4 : Int32.ofNat t + 4 = Int32.ofNat (t + 4) := i32_add t 4
        simp (disch := omega) only [hsub, hi1, hi2, hi3, hi4, slice_at hr, pure_bind, be32]
        obtain ⟨P, B, cap, hb1, hb2, hb3, hb4, hb5, -, -, hhold⟩ := id hO2
        rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (lowered_eq bytes m F)]
        generalize hv : («core:linear/ListView<u8>».mk bytes.block.ptr bytes.len 0 ⟨m.cells.size⟩ (.Some bytes)
          false) = view
        have hadl : «core:zlib/adler32» 1 view (newOut mx).len (Int32.ofNat out.size)
            { m with cells := m.cells.push 0 } F =
            .ok (UInt32.ofNat ((TranslatedAdler32.G out 1 0 0 out.size).2 * 65536 +
              (TranslatedAdler32.G out 1 0 0 out.size).1), { m with cells := m.cells.push 0 }) :=
          TranslatedAdler32.checked_yields out view P 1 0 0 out.size cap F (by rw [← hv, hb1])
            (by rw [← hv, hb2]) (by omega) (by omega) (by decide) (by decide) (by omega) _
            ⟨by simp only [Nat.add_zero, Nat.zero_add] at hhold ⊢; exact hhold, by rw [← hv]; simp⟩
        rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hadl]
        have hmv : view.«$moved» = false := by rw [← hv]
        have hdrop := drop_view_eq view { m with cells := m.cells.push 0 } F (by rw [← hv]) (by rw [← hv]; simp)
        simp only [hmv, Bool.not_false, ↓reduceIte]
        rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ hdrop]
        rw [u32be_ok data t (by omega)] at hzo
        unfold u32v at hzo
        rw [← TranslatedAdler32.spec_eq_G]
        have hO3 := OutG.recell (OutG.recell hO2 (m.cells.push 0)) ((m.cells.push 0).set! view.released.id 1)
        by_cases heq : adler32 out = UInt32.ofNat
          (((data[t]!.toNat * 256 + data[t + 1]!.toNat) * 256 + data[t + 2]!.toNat) * 256 + data[t + 3]!.toNat)
        · simp only [heq, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte] at hzo ⊢
          exact ⟨_, _, rfl, out, t + 4, hzo, rfl, by omega, by rw [Nat.zero_add], hO3⟩
        · have hne : (adler32 out != UInt32.ofNat
              (((data[t]!.toNat * 256 + data[t + 1]!.toNat) * 256 + data[t + 2]!.toNat) * 256 +
                data[t + 3]!.toNat)) = true := bne_iff_ne.mpr heq
          have hne' := hne
          rw [bne_comm] at hne'
          simp only [hne, hne', ↓reduceIte] at hzo ⊢
          refine ⟨_, _, rfl, ?_⟩
          exact ⟨fun r hzr => (by rw [hzo] at hzr; cases hzr), out, hO3⟩
    · intro m hD
      obtain ⟨hE, bytes, out, rfl, hO2⟩ := hD
      refine ⟨_, m, rfl, fun r hzr => ?_, out, hO2⟩
      obtain ⟨st, hst, heq⟩ := hzb r hzr
      rw [hst] at hE
      obtain ⟨hlt, rfl⟩ := hE
      exact ⟨by rw [← heq]; simpa using hlt, rfl⟩
  · have hz := zlibAt_bad data (by omega) hh
    unfold HdrOk at hh
    by_cases h1 : data[0]!.toNat % 16 = 8 <;> by_cases h2 : data[0]!.toNat / 16 > 7 <;>
      by_cases h3 : (data[0]!.toNat * 256 + data[1]!.toNat) % 31 = 0 <;>
      by_cases h4 : data[1]!.toNat &&& 32 = 0 <;>
      simp only [h1, h2, h3, h4, decide_true, decide_false, Bool.not_true, Bool.not_false, Bool.false_eq_true,
        ↓reduceIte, not_true, not_false_eq_true, and_true, and_false] at hh ⊢ <;>
      exact ⟨_, mem, rfl, fun r h => absurd h (hz r), _, hO'⟩

/-- info: 'TranslatedInflateZlib.zlib_at_reaches' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms zlib_at_reaches

theorem zlib_at_short (inp : Bytes) (data : ByteArray) (hr : Rep inp data) (linear : Lin) (o : Output) (mem : Mem)
    (F : Nat) (h6 : data.size < 6) :
    «core:zlib/zlib_at» (sliceOf inp) linear 0 o mem F = .ok ((.Err .DataTooShort, o), mem) := by
  have hshort : decide (Int32.ofNat data.size - 0 < 6) = true := by
    simp only [decide_eq_true_iff]
    rw [Int32.sub_zero, show (6 : Int32) = Int32.ofNat 6 from rfl, i32_lt _ _ (by omega) (by omega)]
    exact h6
  simp only [«core:zlib/zlib_at», slice_len hr, pure_bind, hshort, ↓reduceIte]
  rfl

/-- A zlib stream the spec accepts ends past its header and trailer, within
the input. -/
theorem zlibAt_bounds (data : ByteArray) (out : ByteArray) (t : Nat) (h : zlibAt data 0 = .ok (out, t)) :
    6 ≤ t ∧ t ≤ data.size := by
  by_cases h2 : 2 ≤ data.size
  · by_cases hh : HdrOk data[0]!.toNat data[1]!.toNat
    · rw [zlibAt_run data h2 hh] at h
      generalize hw : 2 ^ (data[0]!.toNat / 16 + 8) = w at h
      rcases hR : blocks (data.size * 8 + 1) ⟨data, w⟩ ⟨2 * 8, .empty⟩ with err | ⟨⟨⟩, st⟩
      · rw [hR] at h; cases h
      · rw [hR] at h
        have h16 := ((blocks_within (data.size * 8 + 1) ⟨data, w⟩ ⟨2 * 8, .empty⟩
          (by unfold left; dsimp only; omega)).2 () st hR).1
        dsimp only at h16
        simp only [bind, Except.bind] at h
        by_cases ht : (st.pos + 7) / 8 + 4 ≤ data.size
        · rw [u32be_ok data _ ht] at h
          by_cases hb : (UInt32.ofNat (u32v data ((st.pos + 7) / 8)) != adler32 st.out) = true
          · simp [hb, throw, throwThe, MonadExceptOf.throw] at h
          · simp only [hb, Bool.false_eq_true, ↓reduceIte, pure, Except.pure, Except.ok.injEq, Prod.mk.injEq] at h
            omega
        · rcases hu : u32be data ((st.pos + 7) / 8) with _ | v
          · rw [hu] at h; cases h
          · exact absurd hu (u32be_short data _ (by omega) v)
    · exact absurd h (zlibAt_bad data h2 hh _)
  · have h1 : ¬ 0 + 1 < data.size := by omega
    by_cases h0 : 0 < data.size <;> simp [zlibAt, byteAt, h0, h1, bind, Except.bind] at h

theorem decompress_zlib (data : ByteArray) :
    Zlib.decompress .zlib data = match zlibAt data 0 with
      | .ok (out, t) => if t != data.size then .error .trailingData else .ok out
      | .error e => .error e := by
  simp only [Zlib.decompress, decodeAt, bind, Except.bind, show (Format.zlib == Format.gzip) = false from rfl,
    Bool.false_eq_true, ↓reduceIte]
  rcases zlibAt data 0 with e | ⟨out, t⟩
  · rfl
  · by_cases h : t = data.size
    · simp [h, pure, Except.pure]
    · simp [h, pure, Except.pure, throw, throwThe, MonadExceptOf.throw]

/-! ## `decompress` from a fresh instance -/

/-- The first `realloc` of a fresh instance hands out `n` bytes, or the null
block for none. -/
theorem first_alloc (n F : Nat) (hn : n < 2 ^ 31) (hF : 33 < F) (hroom : 152 + wide n < 2 ^ 32) :
    ∃ p mem1 bs bins fr, Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat 0) (Int32.ofNat 0)
        (Int32.ofNat 16) (Int32.ofNat n) default F = .ok (Wado.cast (UInt32.ofNat p), mem1) ∧
      Heap bs bins fr mem1 ∧ fr ≤ 152 + wide n ∧ Owns mem1 p n ∧ p + n < 2 ^ 32 ∧ p + n ≤ mem1.bytes.size ∧
      p + n ≤ mem1.written.size ∧ (0 < n → (p, n) ∈ mem1.blocks ∧ p ≠ 0) ∧ (n = 0 → p = 0 ∧ bs = []) := by
  rw [realloc_first F _ _ _ _]
  by_cases hn0 : n = 0
  · subst hn0
    refine ⟨0, started, [], fun _ => [], 152, realloc_null_ok started F started_heap _ _, started_heap, by omega,
      Or.inr ⟨rfl, rfl⟩, by decide, Nat.zero_le _, Nat.zero_le _, fun h => absurd h (Nat.lt_irrefl _),
      fun _ => ⟨rfl, rfl⟩⟩
  · obtain ⟨mem1, p, bs, bins, fr, hr, hh, hfr, hbl, hpb, -, -, -, -, -, -⟩ :=
      realloc_alloc_ok started F n started_heap _ _ (by omega) hn (by simp; omega) hroom
    have hin : (p, n) ∈ mem1.blocks := by rw [hbl]; exact List.mem_cons_self
    have hb := hh.block hin
    exact ⟨p, mem1, bs, bins, fr, hr, hh, hfr, Or.inl hin, hb.2.2.2, hb.2.2.1, by rw [hh.hwsz]; exact hb.2.2.1,
      fun _ => ⟨hin, by omega⟩, fun h => absurd h hn0⟩

/-- Dropping the output's block and the input's, or the input's alone,
returns. -/
theorem drops {α : Type} {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (v : α) (mem : Mem) (F P B Q C : Nat)
    (h : Heap bs bins fr mem) (hP : Owns mem P B) (hQ : Owns mem Q C) (hPQ : (Q, C) ∈ mem.blocks → Q ≠ P) :
    (∃ mem', («core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat P, bytes := Int32.ofNat B } >>= fun _ =>
      «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat Q, bytes := Int32.ofNat C } >>= fun _ => pure v) mem F = .ok (v, mem')) ∧
    ∃ mem', («core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop»
        { ptr := Int32.ofNat Q, bytes := Int32.ofNat C } >>= fun _ => pure v) mem F = .ok (v, mem') := by
  obtain ⟨m1, bs1, bins1, h1, hh1, hk⟩ := drop_ok mem F P B h hP
  have hQ1 : Owns m1 Q C := by
    rcases hQ with hq | hq
    · exact Or.inl (hk _ hq (hPQ hq))
    · exact Or.inr hq
  obtain ⟨m2, -, -, h2, -, -⟩ := drop_ok m1 F Q C hh1 hQ1
  obtain ⟨m3, -, -, h3, -, -⟩ := drop_ok mem F Q C h hQ
  exact ⟨⟨m2, by rw [bind_ok _ _ _ _ _ _ h1, bind_ok _ _ _ _ _ _ h2]; rfl⟩,
    ⟨m3, by rw [bind_ok _ _ _ _ _ _ h3]; rfl⟩⟩

/-- Each path through the drops that end `decompress`: the blocks whose flags
say they were not moved are dropped. -/
local macro "close_drops" d2:ident d1:ident : tactic =>
  `(tactic| ((repeat' split) <;> first | with_reducible exact $d2 | with_reducible exact $d1 | exact ⟨_, rfl⟩))

theorem exists_split {α : Type} {m : M α} {mem : Mem} {F : Nat} {Pr : α → Prop} (v : α)
    (hc : ∃ m', m mem F = .ok (v, m')) (hp : Pr v) : ∃ r m', m mem F = .ok (r, m') ∧ Pr r :=
  let ⟨m', h⟩ := hc; ⟨v, m', h, hp⟩

abbrev ListRes := «core:prelude/option.wado/Result<core:prelude/list.wado/List<u8>,core:zlib/ZlibError>»

abbrev DRes :=
  «core:prelude/option.wado/Result<[i32,core:prelude/option.wado/Option<core:zlib/GzipHeader>],core:zlib/ZlibError>» ×
    Output

/-- The header `decode_at` returns: a gzip member's, or none. -/
abbrev HdrOpt := «core:prelude/option.wado/Option<core:zlib/GzipHeader>»

abbrev LoopSt := Lin × Output × Int32 × ListRes

/-- A pass of `decompress`'s loop over the members after the first. -/
def memberPass (bytes : «core:prelude/slice.wado/Slice<u8>») (format : «core:zlib/Format») :
    LoopSt → Wado.M (Step LoopSt)
  | (linear, output, «end», «$returned») => do
    let mut linear := linear
    let mut output := output
    let mut «end» := «end»
    let mut «$returned» := «$returned»
    if (!(← if (format == «core:zlib/Format».Gzip) then (do pure (← «core:zlib/starts_gzip_member» bytes «end»)) else (do pure false))) then
      return .done 0 (linear, output, «end», «$returned»)
    let («$result_4», «$lent_5») ← «core:zlib/decode_at» bytes linear «end» format output
    output := «$lent_5»
    let mut «$value_6» : (Int32 × «core:prelude/option.wado/Option<core:zlib/GzipHeader>») := default
    match «$result_4» with
    | «core:prelude/option.wado/Result<[i32,core:prelude/option.wado/Option<core:zlib/GzipHeader>],core:zlib/ZlibError>».Ok («$qm_v$9») =>
      «$value_6» := «$qm_v$9»
    | «core:prelude/option.wado/Result<[i32,core:prelude/option.wado/Option<core:zlib/GzipHeader>],core:zlib/ZlibError>».Err («$qm_e$10») =>
      let «$drop_spill_12» : «core:prelude/option.wado/Result<core:prelude/list.wado/List<u8>,core:zlib/ZlibError>» := («core:prelude/option.wado/Result<core:prelude/list.wado/List<u8>,core:zlib/ZlibError>».Err «$qm_e$10»)
      if (!output.«$moved») then
        if (!output.bytes.«$moved») then
          if (!output.bytes.block.«$moved») then
            let _ := (← «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» output.bytes.block)
            pure ()
          output := { output with bytes := { output.bytes with block := ({ (default : «core:linear/Block») with «$moved» := true } : «core:linear/Block») } }
          pure ()
        output := { output with bytes := ({ (default : «core:linear/LinearArray<u8>») with «$moved» := true } : «core:linear/LinearArray<u8>») }
        pure ()
      if (!linear.«$moved») then
        if (!linear.block.«$moved») then
          let _ := (← «core:linear/core:linear/Block^core:prelude/traits.wado/Drop::drop» linear.block)
          pure ()
        linear := { linear with block := ({ (default : «core:linear/Block») with «$moved» := true } : «core:linear/Block») }
        pure ()
      «$returned» := «$drop_spill_12»
      return .done 1 (linear, output, «end», «$returned»)
    «end» := «$value_6».fst
    return .next (linear, output, «end», «$returned»)

/-- How `decompress`'s loop leaves for the spec's result `W` before its check
for trailing data: where the spec ends, its output in the output's array; or
with an error, `OutputExceedsMax` where the spec succeeds. -/
def LPost (W : Except Error (ByteArray × Nat)) (data : ByteArray) (p mx : Nat) : Nat × LoopSt → Mem → Prop
  | (0, (lin, o, k, _)), mem => lin = linAt p data.size ∧ ∃ out t base, W = .ok (out, t) ∧ k = Int32.ofNat t ∧
      t ≤ data.size ∧ out.size ≤ mx ∧ o.len = Int32.ofNat out.size ∧
      OutG base 0 .empty [(p, data.size)] (Holds p data 0 data.size) o.bytes out mem
  | (1, (_, _, _, ret)), _ => ∃ e, ret = .Err e ∧ ∀ r, W = .ok r → mx < r.1.size ∧ e = .OutputExceedsMax
  | _, _ => False

/-- What `decompress` does past its first `decode_at`, for the spec's result
`W`: on an error, the output in a block of the heap; otherwise its loop ends as
`LPost` says. -/
def Cont (W : Except Error (ByteArray × Nat)) (data : ByteArray) (p mx : Nat) (bytes : «core:prelude/slice.wado/Slice<u8>»)
    (fmt : «core:zlib/Format») (F : Nat) : DRes → Mem → Prop
  | (.Ok (k, _), o), mem => ∃ r mem', Wado.loop (linAt p data.size, o, k, default) (memberPass bytes fmt) mem F =
      .ok (r, mem') ∧ LPost W data p mx r mem'
  | (.Err e, o), mem => (∀ r, W = .ok r → mx < r.1.size ∧ e = .OutputExceedsMax) ∧
      ∃ base out, OutG base 0 .empty [(p, data.size)] (Holds p data 0 data.size) o.bytes out mem

/-- What `decode_at` returns for the spec's result `M` of the stream at the
start of `data`: its output and where it ends, within `max`; or an error,
`OutputExceedsMax` where the spec succeeds. Either way the output is in a block
of the heap below `base`. `Q` is what the format keeps of the output's other
fields, and `Hd` what it says of the header. -/
def DPost (M : Except Error (ByteArray × Nat)) (data : ByteArray) (p mx base : Nat) (Q : Output → Prop)
    (Hd : HdrOpt → Prop) : DRes → Mem → Prop
  | (.Ok (k, hdr), o), mem => ∃ out t, M = .ok (out, t) ∧ k = Int32.ofNat t ∧ t ≤ data.size ∧ out.size ≤ mx ∧
      o.len = Int32.ofNat out.size ∧
      OutG base 0 .empty [(p, data.size)] (Holds p data 0 data.size) o.bytes out mem ∧ Q o ∧ Hd hdr
  | (.Err e, o), mem => (∀ r, M = .ok r → mx < r.1.size ∧ e = .OutputExceedsMax) ∧
      ∃ out, OutG base 0 .empty [(p, data.size)] (Holds p data 0 data.size) o.bytes out mem

/-- On an empty input, `decode_at` fails from a fresh output, whatever it took
from the heap and gave back. -/
def EmptyFails (input : Bytes) (data : ByteArray) (fmt : «core:zlib/Format») (mx F : Nat) : Prop :=
  data.size = 0 → Reaches F («core:zlib/decode_at» (sliceOf input) (linAt 0 0) 0 fmt (newOut (clampMax mx)))
    (fun m => ∃ bins fr, Heap [] bins fr m ∧ fr + wide 5800 < 2 ^ 32)
    (fun r m => ∃ e, r = (.Err e, newOut (clampMax mx)) ∧ ∃ bs bins fr, Heap bs bins fr m)

/-- On a nonempty input in the block at `p`, `decode_at` decodes the stream at
its start from a fresh output as the spec's `M` says, given room for `K` more
bytes of heap and an output of `L` beside the heap below `fr`. -/
def FirstReaches (input : Bytes) (data : ByteArray) (fmt : «core:zlib/Format»)
    (M : Except Error (ByteArray × Nat)) (mx F K L : Nat) (Q : Output → Prop) (Hd : HdrOpt → Prop) : Prop :=
  ∀ p fr, 0 < data.size → p + data.size < 2 ^ 32 →
    fr + K + wide 5800 + 8 * (min (clampMax mx) L + 273) + 1024 < 2 ^ 32 →
    Reaches F («core:zlib/decode_at» (sliceOf input) (linAt p data.size) 0 fmt (newOut (clampMax mx)))
      (OutG fr 0 .empty [(p, data.size)] (Holds p data 0 data.size) (newOut (clampMax mx)).bytes .empty)
      (DPost M data p (clampMax mx) (fr + wide 5800) Q Hd)

/-- In a format of one stream, `decompress`'s loop over the members after the
first leaves on its first pass. -/
theorem cont_single {W : Except Error (ByteArray × Nat)} {data : ByteArray} {p mx base F : Nat}
    {Q : Output → Prop} {Hd : HdrOpt → Prop} {bytes : «core:prelude/slice.wado/Slice<u8>»} {fmt : «core:zlib/Format»}
    (hg : (fmt == .Gzip) = false) (hF : 0 < F) (r : DRes) (mem : Mem) (h : DPost W data p mx base Q Hd r mem) :
    Cont W data p mx bytes fmt F r mem := by
  obtain ⟨⟨k, hdr⟩ | e, o⟩ := r
  · obtain ⟨out, t, hz, rfl, ht, hsz, hol, hO, -⟩ := h
    exact ⟨_, mem, loop_exits (H := fun _ => True) _ _ (fun _ => _) 0 F _ rfl hF
      (fun _ h => absurd h (Nat.not_lt_zero _))
      (fun _ _ => by simp only [memberPass, hg, Bool.false_eq_true, ↓reduceIte, pure_bind]; rfl) mem trivial,
      rfl, out, t, base, hz, rfl, ht, hsz, hol, hO⟩
  · exact ⟨h.1, base, h.2⟩

/-- A fresh instance, once `init` has run, the input is copied to linear memory
at `p`, and `Output::new` has made the output. -/
theorem fresh_input (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hF : 2 ^ 30 < F) :
    init default F = .ok ((), default) ∧ ∃ p mem2 bs bins fr,
      «core:linear/core:linear/LinearArray<u8>::of_bytes<core:prelude/bytes.wado/ByteSlice>» (sliceOf input) 0
        (Int32.ofNat data.size) 0 default F = .ok (linAt p data.size, mem2) ∧
      «core:zlib/core:zlib/Output::new» (Int32.ofNat mx) mem2 F = .ok (newOut (clampMax mx), mem2) ∧
      Heap bs bins fr mem2 ∧ fr ≤ data.size + 183 ∧ p + data.size < 2 ^ 32 ∧
      (data.size = 0 → p = 0 ∧ bs = []) ∧
      (0 < data.size →
        OutG fr 0 .empty [(p, data.size)] (Holds p data 0 data.size) (newOut (clampMax mx)).bytes .empty mem2) := by
  have h30 := hr.h30
  have hw : wide data.size ≤ data.size + 31 := by unfold wide; omega
  obtain ⟨p, mem1, bs1, bins1, fr1, hR, hH1, hfr1, hown1, hp32, hpb, hpw, hpos, hzero⟩ :=
    first_alloc data.size F (by omega) (by omega) (by omega)
  obtain ⟨mem2, hob, hhold, htch, -, -⟩ :=
    of_bytes_ok input data hr.hu hr.hd hr.hsz hr.h30 default mem1 p F hR hp32 hpb hpw (by omega)
  have hH2 : Heap bs1 bins1 fr1 mem2 := by
    by_cases hn0 : data.size = 0
    · exact hH1.untouched (hn0 ▸ htch)
    · exact hH1.touched htch (hpos (by omega)).1 (Nat.le_refl _) (Nat.le_refl _)
  refine ⟨init_yields F (by omega) default trivial, p, mem2, bs1, bins1, fr1, hob, new_yields mx F hmx mem2 hH2,
    hH2, by omega, hp32, hzero, fun hn => ?_⟩
  have hp0 := hpos hn
  exact ⟨0, 0, 0, rfl, rfl, Nat.le_refl _, Nat.le_refl _, by decide, Nat.zero_le _,
    ⟨⟨Nat.zero_le _, Nat.zero_le _, Nat.zero_le _, hhold, ⟨by simp, by simp, fun k _ hk => absurd hk (by simp)⟩,
      Or.inr ⟨rfl, rfl⟩,
      fun x hx => by rw [List.mem_singleton.mp hx]; exact ⟨htch.2.2.1 ▸ hp0.1, hp0.2⟩,
      bs1, bins1, fr1, 0, hH2, by omega, Or.inl ⟨rfl, rfl⟩⟩,
     ⟨by simp, by simp, fun k _ hk => absurd hk (by simp)⟩⟩⟩

/-- `Output::to_list` copies the output out of its block. -/
theorem to_list_ok {base : Nat} {S : List (Nat × Nat)} {Fr : Mem → Prop} (o : Output) (out : ByteArray) (mem : Mem)
    (F : Nat) (hol : o.len = Int32.ofNat out.size) (hsz : out.size < 2 ^ 30) (hF : out.size < F)
    (hO : OutG base 0 .empty S Fr o.bytes out mem) :
    «core:zlib/core:zlib/Output::to_list» o mem F = .ok ({ repr := out.data, used := Int32.ofNat out.size }, mem) := by
  obtain ⟨P, B, cap, hb1, hb2, hb3, hb4, hb5, -, -, hhold⟩ := hO
  have hassert : (decide ((0 : Int32) ≤ Int32.ofNat out.size) &&
      decide (Int32.ofNat out.size ≤ Int32.ofNat cap)) = true := by
    simp only [Bool.and_eq_true, decide_eq_true_eq]
    rw [show (0 : Int32) = Int32.ofNat 0 from rfl, i32_le _ _ (by omega) (by omega), i32_le _ _ (by omega) (by omega)]
    omega
  simp only [«core:zlib/core:zlib/Output::to_list», «core:linear/core:linear/LinearArray<u8>::to_byte_list»,
    «core:linear/core:linear/LinearArray<u8>::len», «core:linear/core:linear/LinearArray<u8>::to_byte_list$unchecked»,
    hol, hb2, hb1, hassert, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind]
  exact to_list_yields out P F hsz hF mem (by simpa using hhold)

theorem input_slice (input : Bytes) :
    «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList^core:prelude/bytes.wado/AsByteSlice::as_byte_slice»
      input = pure (sliceOf input) := rfl

/-- The room `FirstReaches` asks for, from a fresh instance's. -/
theorem fresh_room {n K L mx fr : Nat} (hfr : fr ≤ n + 183) (hmem : n + K + 8 * min mx L + 2 ^ 16 < 2 ^ 32) :
    fr + K + wide 5800 + 8 * (min (clampMax mx) L + 273) + 1024 < 2 ^ 32 := by
  -- `omega` exceeds the recursion depth on this one.
  have hcm : min (clampMax mx) L ≤ min mx L := by unfold clampMax; omega
  exact Nat.lt_of_le_of_lt (show _ ≤ n + K + 8 * min mx L + 2 ^ 16 by
    rw [show wide 5800 = 5824 from rfl]; omega) hmem

/-- From `start`, `decode` copies the input to linear memory at `p` and makes
the output, leaving an empty heap where the input is empty, and otherwise the
input's block beside the heap below `fr`. -/
def Started (input : Bytes) (data : ByteArray) (mx F : Nat) (start : Mem) (fr : Nat) : Prop :=
  ∃ p mem2, «core:linear/core:linear/LinearArray<u8>::of_bytes<core:prelude/bytes.wado/ByteSlice>» (sliceOf input) 0
      (Int32.ofNat data.size) 0 start F = .ok (linAt p data.size, mem2) ∧
    «core:zlib/core:zlib/Output::new» (Int32.ofNat mx) mem2 F = .ok (newOut (clampMax mx), mem2) ∧
    p + data.size < 2 ^ 32 ∧
    (data.size = 0 → p = 0 ∧ ∃ bins fr0, Heap [] bins fr0 mem2 ∧ fr0 + wide 5800 < 2 ^ 32) ∧
    (0 < data.size →
      OutG fr 0 .empty [(p, data.size)] (Holds p data 0 data.size) (newOut (clampMax mx)).bytes .empty mem2)

theorem fresh_started (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hF : 2 ^ 30 < F) :
    init default F = .ok ((), default) ∧ ∃ fr, fr ≤ data.size + 183 ∧ Started input data mx F default fr := by
  obtain ⟨hi, p, mem2, bs1, bins1, fr1, hob, hnew, hH2, hfr1, hp32, hzero, hO⟩ :=
    fresh_input input data hr mx F hmx hF
  refine ⟨hi, fr1, hfr1, p, mem2, hob, hnew, hp32, fun hn0 => ?_, hO⟩
  obtain ⟨hp, rfl⟩ := hzero hn0
  exact ⟨hp, bins1, fr1, hH2, by rw [show wide 5800 = 5824 from rfl]; omega⟩

/-- From `start`, whose `realloc` does what the heap `mem`'s does, `decode`
copies a nonempty input to a new block of the heap and makes the output. -/
theorem heap_started {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (start mem : Mem) (F : Nat)
    (hfirst : ReallocsAs start mem F) (h : Heap bs bins fr mem) (input : Bytes) (data : ByteArray)
    (hr : Rep input data) (mx : Nat) (hmx : mx < 2 ^ 31) (hpos : 0 < data.size) (hF : 2 ^ 30 < F)
    (hroom : fr + data.size + 2 ^ 16 < 2 ^ 32) :
    ∃ fr1, fr1 ≤ fr + data.size + 31 ∧ Started input data mx F start fr1 := by
  have h30 := hr.h30
  have hl := h.core.tiles.length
  have h32 := h.core.hfr32
  have hw : wide data.size ≤ data.size + 31 := by unfold wide; omega
  obtain ⟨mem1, p, bs1, bins1, fr1, hR, hH1, hfr1, hbl, hpb, -, -, -, -, -, -⟩ :=
    realloc_alloc_ok mem F data.size h (Int32.ofNat 0) (Int32.ofNat 16) hpos (by omega) (by omega) (by omega)
  have hin : (p, data.size) ∈ mem1.blocks := by rw [hbl]; exact List.mem_cons_self
  have hb := hH1.block hin
  rw [← hfirst] at hR
  obtain ⟨mem2, hob, hhold, htch, -, -⟩ := of_bytes_ok input data hr.hu hr.hd hr.hsz hr.h30 start mem1 p F hR
    hb.2.2.2 hb.2.2.1 (by rw [hH1.hwsz]; exact hb.2.2.1) (by omega)
  have hH2 : Heap bs1 bins1 fr1 mem2 := hH1.touched htch hin (Nat.le_refl _) (Nat.le_refl _)
  have hp0 : p ≠ 0 := by omega
  refine ⟨fr1, by omega, p, mem2, hob, new_yields mx F hmx mem2 hH2, hb.2.2.2, fun h0 => absurd h0 (by omega),
    fun _ => ?_⟩
  exact ⟨0, 0, 0, rfl, rfl, Nat.le_refl _, Nat.le_refl _, by decide, Nat.zero_le _,
    ⟨⟨Nat.zero_le _, Nat.zero_le _, Nat.zero_le _, hhold, ⟨by simp, by simp, fun k _ hk => absurd hk (by simp)⟩,
      Or.inr ⟨rfl, rfl⟩,
      fun x hx => by rw [List.mem_singleton.mp hx]; exact ⟨htch.2.2.1 ▸ hin, hp0⟩,
      bs1, bins1, fr1, 0, hH2, by omega, Or.inl ⟨rfl, rfl⟩⟩,
     ⟨by simp, by simp, fun k _ hk => absurd hk (by simp)⟩⟩⟩

/-- `decompress`, run from a fresh instance after `init`, returns what the spec
`S` does, given that it decodes as the spec's `W` does before the check for
trailing data: an output past `max` as `OutputExceedsMax`, and an error where
the spec errs. Its first `decode_at` decodes as the spec's `M` does, and the
loop after it carries that on to `W`. `K` is the heap the members after the
first may take, and `L` bounds the output. -/
theorem decompress_of (input : Bytes) (data : ByteArray) (hr : Rep input data) (fmt : «core:zlib/Format»)
    (M W : Except Error (ByteArray × Nat)) (S : Except Error ByteArray) (mx F K L : Nat) (hmx : mx < 2 ^ 31)
    (hmem : data.size + K + 8 * min mx L + 2 ^ 16 < 2 ^ 32) (hF : 2 ^ 30 + data.size * 8 < F)
    (hS : S = match W with
      | .ok (out, t) => if t != data.size then .error .trailingData else .ok out
      | .error e => .error e)
    (hL : ∀ r, W = .ok r → r.1.size ≤ L)
    (hnone : data.size = 0 → ∀ r, W ≠ .ok r) (hempty : EmptyFails input data fmt mx F)
    (Q : Output → Prop) {Hd : HdrOpt → Prop} (hreach : FirstReaches input data fmt M mx F K L Q Hd)
    (hcont : ∀ p fr, 0 < data.size → p + data.size < 2 ^ 32 →
      fr + K + wide 5800 + 8 * (min (clampMax mx) L + 273) + 1024 < 2 ^ 32 → ∀ r mem,
      DPost M data p (clampMax mx) (fr + wide 5800) Q Hd r mem →
      Cont W data p (clampMax mx) (sliceOf input) fmt F r mem) :
    ∃ r mem', (init *> «core:zlib/core:zlib/decompress<&core:prelude/bytes.wado/ByteList>» input fmt
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧
      match S with
      | .ok out => r = if out.size ≤ mx then .Ok { repr := out.data, used := Int32.ofNat out.size }
          else .Err .OutputExceedsMax
      | .error _ => ∃ e, r = .Err e := by
  have h30 := hr.h30
  have hcm : clampMax mx ≤ mx ∧ clampMax mx + 273 < 2 ^ 31 := by unfold clampMax; omega
  obtain ⟨hi, p, mem2, bs1, bins1, fr1, hob, hnew, hH2, hfr1, hp32, hzero, hO⟩ :=
    fresh_input input data hr mx F hmx (by omega)
  show ∃ r mem', (init >>= fun _ => _) default F = _ ∧ _
  rw [bind_ok _ _ _ _ _ _ hi]
  simp only [«core:zlib/core:zlib/decompress<&core:prelude/bytes.wado/ByteList>», input_slice, pure_bind,
    wado_default]
  rw [slice_len hr, pure_bind, bind_ok _ _ _ _ _ _ hob, bind_ok _ _ _ _ _ _ hnew]
  by_cases hn0 : data.size = 0
  · obtain ⟨rfl, rfl⟩ := hzero hn0
    obtain ⟨_, mem3, he, e, rfl, bs3, bins3, fr3, hH3⟩ :=
      hempty hn0 mem2 ⟨bins1, fr1, hH2, by rw [show wide 5800 = 5824 from rfl]; omega⟩
    rw [show linAt 0 data.size = linAt 0 0 by rw [hn0], bind_ok _ _ _ _ _ _ he]
    simp only [show (newOut (clampMax mx)).«$moved» = false from rfl,
      show (newOut (clampMax mx)).bytes.«$moved» = false from rfl,
      show (newOut (clampMax mx)).bytes.block.«$moved» = false from rfl,
      Bool.not_false, ↓reduceIte]
    obtain ⟨⟨m', hm'⟩, -⟩ := drops (.Err e : ListRes) mem3 F 0 0 0 0 hH3 (Or.inr ⟨rfl, rfl⟩)
      (Or.inr ⟨rfl, rfl⟩) (fun h => absurd (hH3.block h).1 (Nat.lt_irrefl 0))
    refine ⟨_, m', hm', ?_⟩
    rw [hS]
    rcases hz : W with e | ⟨out, t⟩
    · exact ⟨_, rfl⟩
    · exact absurd hz (hnone hn0 _)
  have hroom := fresh_room (K := K) (L := L) hfr1 hmem
  obtain ⟨res, mem3, hz3, hpost⟩ := hreach p fr1 (by omega) hp32 hroom mem2 (hO (by omega))
  have hpost := hcont p fr1 (by omega) hp32 hroom res mem3 hpost
  rw [bind_ok _ _ _ _ _ _ hz3]
  have hexceeds : ∀ e, (∀ r, W = .ok r → clampMax mx < r.1.size ∧ e = .OutputExceedsMax) →
      match S with
      | .ok out => (.Err e : ListRes) = if out.size ≤ mx then .Ok { repr := out.data, used := Int32.ofNat out.size }
          else .Err .OutputExceedsMax
      | .error _ => ∃ e', (.Err e : ListRes) = .Err e' := fun e hE => by
    rw [hS]
    rcases hz : W with e' | ⟨out', t⟩
    · exact ⟨_, rfl⟩
    · obtain ⟨hlt, rfl⟩ := hE (out', t) hz
      have hLo : out'.size ≤ L := hL _ hz
      by_cases ht : t = data.size
      · simp only [ht, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte,
          show ¬ out'.size ≤ mx by simp only [clampMax] at hlt; omega]
      · simp only [bne_iff_ne.mpr ht, ↓reduceIte]
        exact ⟨_, rfl⟩
  obtain ⟨r0, o⟩ := res
  rcases r0 with ⟨k, hdr⟩ | e
  · obtain ⟨r, mem4, hl, hlp⟩ := hpost
    simp only [pure_bind]
    erw [bind_ok _ _ _ _ _ _ hl]
    obtain ⟨ex, lin, o4, k4, ret⟩ := r
    rcases ex with _ | _ | ex
    · obtain ⟨rfl, out, t, base4, hzt, rfl, htn, hsz, hol, hOG⟩ := hlp
      have hLo : out.size ≤ L := hL _ hzt
      have htl := to_list_ok o4 out mem4 F hol (by omega) (by omega) hOG
      obtain ⟨P, B, cap, hb1, -, -, -, -, -, ⟨-, -, -, -, -, hoP, hSup, bs3, bins3, fr3, -, hH3, -, -⟩, -⟩ := hOG
      obtain ⟨hp3, hpP⟩ := hSup (p, data.size) (List.mem_singleton_self _)
      simp only [show ((0 : Nat) == 1) = false from rfl, Bool.false_eq_true, ↓reduceIte,
        TranslatedInflateTableEdge.i32_bne t data.size (by omega) (by omega)]
      rw [hb1]
      simp only [Bool.not_false, ↓reduceIte]
      rw [hS]
      by_cases htn' : t = data.size
      · subst htn'
        simp only [ne_eq, not_true_eq_false, decide_false, Bool.false_eq_true, ↓reduceIte]
        rw [bind_ok _ _ _ _ _ _ htl]
        obtain ⟨d2, d1⟩ := drops (.Ok { repr := out.data, used := Int32.ofNat out.size } : ListRes) mem4 F P B p
          data.size hH3 hoP (Or.inl hp3) (fun _ => hpP)
        refine exists_split (.Ok { repr := out.data, used := Int32.ofNat out.size }) (by close_drops d2 d1) ?_
        simp only [hzt, bne_self_eq_false, Bool.false_eq_true, ↓reduceIte, show out.size ≤ mx by omega]
      · obtain ⟨d2, d1⟩ := drops (.Err .TrailingData : ListRes) mem4 F P B p data.size hH3 hoP (Or.inl hp3)
          (fun _ => hpP)
        simp only [htn', ne_eq, not_false_eq_true, decide_true, ↓reduceIte]
        refine exists_split (.Err .TrailingData) (by close_drops d2 d1) ?_
        simp only [hzt, bne_iff_ne.mpr htn', ↓reduceIte]
        exact ⟨_, rfl⟩
    · obtain ⟨e, rfl, hE⟩ := hlp
      simp only [show ((0 + 1 : Nat) == 1) = true from rfl, ↓reduceIte]
      exact ⟨_, mem4, rfl, hexceeds e hE⟩
    · exact hlp.elim
  · obtain ⟨hE, base, out, hOG⟩ := hpost
    dsimp only
    obtain ⟨P, B, cap, hb1, -, -, -, -, -, ⟨-, -, -, -, -, hoP, hSup, bs3, bins3, fr3, -, hH3, -, -⟩, -⟩ := hOG
    obtain ⟨hp3, hpP⟩ := hSup (p, data.size) (List.mem_singleton_self _)
    obtain ⟨d2, d1⟩ := drops (.Err e : ListRes) mem3 F P B p data.size hH3 hoP (Or.inl hp3) (fun _ => hpP)
    exact exists_split (.Err e) (by rw [hb1]; close_drops d2 d1) (hexceeds e hE)

/-- info: 'TranslatedInflateZlib.decompress_of' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decompress_of

theorem decode_spec (fmt : Format) (data : ByteArray) :
    Zlib.decode fmt data = match decodeAt fmt data 0 with
      | .ok (out, t) => .ok (out, data.extract t data.size)
      | .error e => .error e := by
  simp only [Zlib.decode, bind, Except.bind]
  rcases decodeAt fmt data 0 with e | ⟨out, t⟩ <;> rfl

abbrev DecRes := «core:prelude/option.wado/Result<core:zlib/Decoded,core:zlib/ZlibError>»

/-- What `decode` of `input`, whose bytes are `data`, returns for each result of
the spec: the output, and the input after the stream as a view of the
input's last bytes, with a header `Hd` holds of; an output past `max` as
`OutputExceedsMax`; and an error where the spec errs. -/
def Decodes (input : Bytes) (data : ByteArray) (mx : Nat) (Hd : HdrOpt → Prop) :
    Except Error (ByteArray × ByteArray) → DecRes → Prop
  | .ok (out, rest), r => if out.size ≤ mx then ∃ h, r = .Ok {
        output := { repr := out.data, used := Int32.ofNat out.size },
        rest := { repr := input.repr, start := Int32.ofNat (data.size - rest.size), «end» := input.used },
        header := h } ∧ Hd h
      else r = .Err .OutputExceedsMax
  | .error _, r => ∃ e, r = .Err e

/-- `decode`, run from `start` as `Started` says, returns what the spec `S`
does, as `Decodes` says, given that `decode_at` decodes the stream as the
spec's `M` does. `L` bounds the output, and `n` the heap `Started` leaves. -/
theorem decode_started (input : Bytes) (data : ByteArray) (hr : Rep input data) (fmt : «core:zlib/Format»)
    (M : Except Error (ByteArray × Nat)) (S : Except Error (ByteArray × ByteArray)) (mx F L : Nat)
    (hmx : mx < 2 ^ 31) (hF : 2 ^ 30 + data.size * 8 < F)
    (hS : S = match M with
      | .ok (out, t) => .ok (out, data.extract t data.size)
      | .error e => .error e)
    (hL : ∀ r, M = .ok r → r.1.size ≤ L)
    (hnone : data.size = 0 → ∀ r, M ≠ .ok r) (hempty : EmptyFails input data fmt mx F)
    (Q : Output → Prop) {Hd : HdrOpt → Prop} (hreach : FirstReaches input data fmt M mx F 0 L Q Hd)
    (start : Mem) (n fr1 : Nat) (hst : Started input data mx F start fr1) (hfr1 : fr1 ≤ n + 183)
    (hmem : n + 8 * min mx L + 2 ^ 16 < 2 ^ 32) :
    ∃ r mem', «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» input fmt (Int32.ofNat mx) start F =
      .ok (r, mem') ∧ Decodes input data mx Hd S r := by
  subst hS
  have h30 := hr.h30
  have hcm : clampMax mx ≤ mx ∧ clampMax mx + 273 < 2 ^ 31 := by unfold clampMax; omega
  have hroom := fresh_room (K := 0) (L := L) hfr1 (by rw [Nat.add_zero]; exact hmem)
  obtain ⟨p, mem2, hob, hnew, hp32, hzero, hO⟩ := hst
  simp only [«core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>», input_slice, pure_bind,
    wado_default]
  rw [slice_len hr, pure_bind, bind_ok _ _ _ _ _ _ hob, bind_ok _ _ _ _ _ _ hnew]
  have hexceeds : ∀ e, (∀ r, M = .ok r → clampMax mx < r.1.size ∧ e = .OutputExceedsMax) →
      Decodes input data mx Hd (match M with
        | .ok (out, t) => .ok (out, data.extract t data.size)
        | .error e => .error e) (.Err e) := fun e hE => by
    rcases hz : M with e' | ⟨out', t⟩
    · exact ⟨_, rfl⟩
    · obtain ⟨hlt, rfl⟩ := hE (out', t) hz
      have hLo : out'.size ≤ L := hL _ hz
      have hmx' : ¬ out'.size ≤ mx := by
        dsimp only at hlt hLo
        have hmin : min (clampMax mx) L = clampMax mx := Nat.min_eq_left (by omega)
        rw [hmin] at hroom
        have h29 : clampMax mx < 2 ^ 29 := by omega
        have hc : clampMax mx = mx := by unfold clampMax at h29 ⊢; omega
        omega
      simp only [Decodes, hmx', ↓reduceIte]
  by_cases hn0 : data.size = 0
  · obtain ⟨rfl, bins0, fr0, hH0, hfr0⟩ := hzero hn0
    obtain ⟨_, mem3, he, e, rfl, bs3, bins3, fr3, hH3⟩ := hempty hn0 mem2 ⟨bins0, fr0, hH0, hfr0⟩
    rw [show linAt 0 data.size = linAt 0 0 by rw [hn0], bind_ok _ _ _ _ _ _ he]
    simp only [show (newOut (clampMax mx)).«$moved» = false from rfl,
      show (newOut (clampMax mx)).bytes.«$moved» = false from rfl,
      show (newOut (clampMax mx)).bytes.block.«$moved» = false from rfl,
      Bool.not_false, ↓reduceIte]
    obtain ⟨⟨m', hm'⟩, -⟩ := drops (.Err e : DecRes) mem3 F 0 0 0 0 hH3 (Or.inr ⟨rfl, rfl⟩)
      (Or.inr ⟨rfl, rfl⟩) (fun h => absurd (hH3.block h).1 (Nat.lt_irrefl 0))
    refine ⟨_, m', hm', ?_⟩
    rcases hz : M with e | ⟨out, t⟩
    · exact ⟨_, rfl⟩
    · exact absurd hz (hnone hn0 _)
  obtain ⟨res, mem3, hz3, hpost⟩ := hreach p fr1 (by omega) hp32 hroom mem2 (hO (by omega))
  rw [bind_ok _ _ _ _ _ _ hz3]
  obtain ⟨r0, o⟩ := res
  rcases r0 with ⟨k, hdr⟩ | e
  · obtain ⟨out, t, hzt, rfl, htn, hsz, hol, hOG, -, hHd⟩ := hpost
    have hLo : out.size ≤ L := hL _ hzt
    have htl := to_list_ok o out mem3 F hol (by omega) (by omega) hOG
    obtain ⟨P, B, cap, hb1, -, -, -, -, -, ⟨-, -, -, -, -, hoP, hSup, bs3, bins3, fr3, -, hH3, -, -⟩, -⟩ := hOG
    obtain ⟨hp3, hpP⟩ := hSup (p, data.size) (List.mem_singleton_self _)
    simp only [pure_bind]
    rw [bind_ok _ _ _ _ _ _ htl, slice_rest hr t htn, pure_bind]
    let d : DecRes := .Ok {
      output := { repr := out.data, used := Int32.ofNat out.size },
      rest := { repr := input.repr, start := Int32.ofNat t, «end» := input.used },
      header := hdr }
    obtain ⟨d2, d1⟩ := drops d mem3 F P B p data.size hH3 hoP (Or.inl hp3) (fun _ => hpP)
    refine exists_split d (by rw [hb1]; close_drops d2 d1) ?_
    rw [hzt]
    simp only [Decodes, show out.size ≤ mx by omega, ↓reduceIte, ByteArray.size_extract]
    exact ⟨hdr, by rw [show data.size - (min data.size data.size - t) = t by omega], hHd⟩
  · obtain ⟨hE, out, hOG⟩ := hpost
    dsimp only
    obtain ⟨P, B, cap, hb1, -, -, -, -, -, ⟨-, -, -, -, -, hoP, hSup, bs3, bins3, fr3, -, hH3, -, -⟩, -⟩ := hOG
    obtain ⟨hp3, hpP⟩ := hSup (p, data.size) (List.mem_singleton_self _)
    obtain ⟨d2, d1⟩ := drops (.Err e : DecRes) mem3 F P B p data.size hH3 hoP (Or.inl hp3) (fun _ => hpP)
    exact exists_split (.Err e) (by rw [hb1]; close_drops d2 d1) (hexceeds e hE)

/-- `decode`, run from a fresh instance after `init`, returns what the spec `S`
does, as `decode_started` says. -/
theorem decode_of (input : Bytes) (data : ByteArray) (hr : Rep input data) (fmt : «core:zlib/Format»)
    (M : Except Error (ByteArray × Nat)) (S : Except Error (ByteArray × ByteArray)) (mx F L : Nat)
    (hmx : mx < 2 ^ 31) (hmem : data.size + 8 * min mx L + 2 ^ 16 < 2 ^ 32) (hF : 2 ^ 30 + data.size * 8 < F)
    (hS : S = match M with
      | .ok (out, t) => .ok (out, data.extract t data.size)
      | .error e => .error e)
    (hL : ∀ r, M = .ok r → r.1.size ≤ L)
    (hnone : data.size = 0 → ∀ r, M ≠ .ok r) (hempty : EmptyFails input data fmt mx F)
    (Q : Output → Prop) {Hd : HdrOpt → Prop} (hreach : FirstReaches input data fmt M mx F 0 L Q Hd) :
    ∃ r mem', (init *> «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» input fmt
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧ Decodes input data mx Hd S r := by
  obtain ⟨hi, fr1, hfr1, hst⟩ := fresh_started input data hr mx F hmx (by omega)
  show ∃ r mem', (init >>= fun _ => _) default F = _ ∧ _
  rw [bind_ok _ _ _ _ _ _ hi]
  exact decode_started input data hr fmt M S mx F L hmx hF hS hL hnone hempty Q hreach default _ fr1 hst hfr1 hmem

/-- `decode` of a nonempty input, run from `start`, whose `realloc` does what
the heap `mem`'s does, returns what the spec `S` does, as `decode_started`
says, given room below 4 GiB for the input beside the heap and the output. -/
theorem decode_from {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (start mem : Mem) (F : Nat)
    (hfirst : ReallocsAs start mem F) (h : Heap bs bins fr mem) (input : Bytes) (data : ByteArray)
    (hr : Rep input data) (hpos : 0 < data.size) (fmt : «core:zlib/Format»)
    (M : Except Error (ByteArray × Nat)) (S : Except Error (ByteArray × ByteArray)) (mx L : Nat)
    (hmx : mx < 2 ^ 31) (hmem : fr + data.size + 8 * min mx L + 2 ^ 16 < 2 ^ 32)
    (hF : 2 ^ 30 + data.size * 8 < F)
    (hS : S = match M with
      | .ok (out, t) => .ok (out, data.extract t data.size)
      | .error e => .error e)
    (hL : ∀ r, M = .ok r → r.1.size ≤ L)
    (Q : Output → Prop) {Hd : HdrOpt → Prop} (hreach : FirstReaches input data fmt M mx F 0 L Q Hd) :
    ∃ r mem', «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» input fmt (Int32.ofNat mx) start F =
      .ok (r, mem') ∧ Decodes input data mx Hd S r := by
  obtain ⟨fr1, hfr1, hst⟩ := heap_started start mem F hfirst h input data hr mx hmx hpos (by omega) (by omega)
  exact decode_started input data hr fmt M S mx F L hmx hF hS hL (fun h0 => absurd h0 (by omega))
    (fun h0 => absurd h0 (by omega)) Q hreach start (fr + data.size) fr1 hst (by omega) hmem

/-- info: 'TranslatedInflateZlib.decode_started' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_started

/-- info: 'TranslatedInflateZlib.decode_of' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_of

/-- info: 'TranslatedInflateZlib.decode_from' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_from

theorem zlib_short (input : Bytes) (data : ByteArray) (hr : Rep input data) (lin : Lin) (o : Output) (mem : Mem)
    (F : Nat) (h6 : data.size < 6) :
    «core:zlib/decode_at» (sliceOf input) lin 0 .Zlib o mem F = .ok ((.Err .DataTooShort, o), mem) := by
  simp only [«core:zlib/decode_at»]
  rw [bind_ok _ _ _ _ _ _ (zlib_at_short input data hr lin o mem F h6)]
  rfl

theorem zlib_empty (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F : Nat) :
    EmptyFails input data .Zlib mx F :=
  fun h0 m ⟨bins, fr, hh, _⟩ => ⟨_, m, zlib_short input data hr _ _ m F (by omega), _, rfl, _, bins, fr, hh⟩

/-- `decode_at` decodes a zlib stream as `zlibAt` does. -/
theorem zlib_first (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F K : Nat)
    (hF : 2 ^ 30 + data.size * 8 < F) :
    FirstReaches input data .Zlib (zlibAt data 0) mx F K (peak data) (fun _ => True) (· = .None) := by
  intro p fr _ hp32 hroom
  have h30 := hr.h30
  have hcm : clampMax mx + 273 < 2 ^ 31 := by unfold clampMax; omega
  -- `omega` exceeds the recursion depth on these two.
  have hF1 : 2 ^ 28 < F := Nat.lt_of_le_of_lt (show 2 ^ 28 ≤ 2 ^ 30 + data.size * 8 by omega) hF
  have hF2 : data.size * 8 + 2 ^ 16 < F := Nat.lt_of_le_of_lt (show _ ≤ 2 ^ 30 + data.size * 8 by omega) hF
  have hroom' : fr + wide 5800 + 8 * (min (clampMax mx) (peak data) + 273) + 1024 < 2 ^ 32 :=
    Nat.lt_of_le_of_lt (Nat.add_le_add_right (Nat.add_le_add_right (Nat.add_le_add_right
      (Nat.le_add_right fr K) _) _) _) hroom
  by_cases h6 : data.size < 6
  · intro mem hO
    refine ⟨_, mem, zlib_short input data hr _ _ mem F h6, ?_⟩
    exact ⟨fun r hz => by have := zlibAt_bounds data r.1 r.2 hz; omega, .empty,
      OutG.mono (Nat.le_add_right _ _) hO⟩
  simp only [«core:zlib/decode_at»]
  refine Reaches.bind (zlib_at_reaches input data hr (linAt p data.size) p (clampMax mx) fr F rfl rfl (by omega) hp32
    hcm hroom' hF1 hF2) ?_
  rintro ⟨r, o⟩
  rcases r with k | e
  · rintro m ⟨out, t, hz, hk, hsz, hol, hOG⟩
    exact ⟨_, m, rfl, out, t, hz, hk, (zlibAt_bounds data out t hz).2, hsz, hol, hOG, trivial, rfl⟩
  · exact fun m h => ⟨_, m, rfl, h⟩

/-- `decompress` of a zlib stream, run from a fresh instance after `init`,
returns what `Zlib.decompress .zlib` does, an output past `max` as
`OutputExceedsMax`, and an error where the spec errs. -/
theorem decompress_eq (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hmem : data.size + 8 * min mx (peak data) + 2 ^ 16 < 2 ^ 32) (hF : 2 ^ 30 + data.size * 8 < F) :
    ∃ r mem', (init *> «core:zlib/core:zlib/decompress<&core:prelude/bytes.wado/ByteList>» input .Zlib
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧
      match Zlib.decompress .zlib data with
      | .ok out => r = if out.size ≤ mx then .Ok { repr := out.data, used := Int32.ofNat out.size }
          else .Err .OutputExceedsMax
      | .error _ => ∃ e, r = .Err e := by
  refine decompress_of input data hr .Zlib (zlibAt data 0) (zlibAt data 0) _ mx F 0 (peak data) hmx
    (by rw [Nat.add_zero]; exact hmem) hF (decompress_zlib data)
    (fun ⟨out, t⟩ hz => by show _ ≤ peakOf _ data; rw [hz]; exact Nat.le_refl _)
    (fun h0 r hz => by have := zlibAt_bounds data r.1 r.2 hz; omega) (zlib_empty input data hr mx F)
    _ (zlib_first input data hr mx F 0 hF) (fun _ _ _ _ _ => cont_single rfl (by omega))

/-- info: 'TranslatedInflateZlib.decompress_eq' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decompress_eq

/-- `decode` of a zlib stream, run from a fresh instance after `init`, returns
what `Zlib.decode .zlib` does, as `Decodes` says, and no header. -/
theorem decode_zlib_eq (input : Bytes) (data : ByteArray) (hr : Rep input data) (mx F : Nat) (hmx : mx < 2 ^ 31)
    (hmem : data.size + 8 * min mx (peak data) + 2 ^ 16 < 2 ^ 32) (hF : 2 ^ 30 + data.size * 8 < F) :
    ∃ r mem', (init *> «core:zlib/core:zlib/decode<&core:prelude/bytes.wado/ByteList>» input .Zlib
        (Int32.ofNat mx)) default F = .ok (r, mem') ∧ Decodes input data mx (· = .None) (Zlib.decode .zlib data) r :=
  decode_of input data hr .Zlib (zlibAt data 0) _ mx F (peak data) hmx hmem hF (decode_spec .zlib data)
    (fun ⟨out, t⟩ hz => by show _ ≤ peakOf _ data; rw [hz]; exact Nat.le_refl _)
    (fun h0 r hz => by have := zlibAt_bounds data r.1 r.2 hz; omega) (zlib_empty input data hr mx F)
    _ (zlib_first input data hr mx F 0 hF)

/-- info: 'TranslatedInflateZlib.decode_zlib_eq' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_zlib_eq

end TranslatedInflateZlib
