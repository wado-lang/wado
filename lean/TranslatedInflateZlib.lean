import TranslatedInflateBlocks
import TranslatedInflateCopy
import TranslatedCrc32
import TranslatedAdler32

/-!
# `decompress` of a zlib stream equals `Zlib.decompress .zlib`
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes TranslatedAllocator TranslatedInflateReserve
  TranslatedInflateGrow TranslatedInflateBlocks TranslatedInflateCopy

namespace TranslatedInflateZlib

abbrev Bytes := «core:prelude/list.wado/List<u8>»
abbrev Lin := «core:linear/LinearArray<u8>»

/-- `init` reads every global and writes nothing. -/
theorem init_yields (F : Nat) (hF : 256 < F) : Yields F init () := by
  simp only [init, «core:zlib/ENOUGH», «core:zlib/$init$ENOUGH», «core:zlib/ENOUGH_LENS», «core:zlib/ENOUGH_DISTS»,
    «core:zlib/INFLATE_ORDER», «core:zlib/$init$INFLATE_ORDER», «core:zlib/CRC_TABLE», «core:zlib/$init$CRC_TABLE»,
    «core:zlib/LENGTH_EXTRA», «core:zlib/$init$LENGTH_EXTRA», «core:zlib/DIST_EXTRA», «core:zlib/$init$DIST_EXTRA»,
    «core:zlib/LENGTH_BASE», «core:zlib/$init$LENGTH_BASE», «core:zlib/DIST_BASE», «core:zlib/$init$DIST_BASE»,
    «core:zlib/BL_ORDER», «core:zlib/$init$BL_ORDER»,
    «core:prelude/list.wado/core:prelude/list.wado/List<i32>^core:prelude/traits.wado/From<Array<T#core:prelude/list.wado/2514>>::from»,
    Builtin.array_len, pure_bind]
  exact Yields.bind (TranslatedCrc32.table_yields F hF _) (Yields.pure _ _ _)

/-- Dropping a block the heap owns, or the null one, frees it and keeps every
other. -/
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

theorem new_yields {bs : List Blk} {bins : Nat → List Nat} {fr : Nat} (mx F : Nat) (hmx : mx < 2 ^ 30) :
    Yields F («core:zlib/core:zlib/Output::new» (Int32.ofNat mx)) (newOut mx) (Heap bs bins fr) := by
  intro mem h
  have hdiv : (WDiv.div (Int32.ofNat 2147483647) (Int32.ofNat 1) : M Int32) = pure (Int32.ofNat 2147483647) := rfl
  have hm : mx < 2147483647 - (258 + 15) := by omega
  have hr : Builtin.realloc «core:allocator/freelist_realloc» (Int32.ofNat 0) (Int32.ofNat 0) (Int32.ofNat 16)
      (Int32.ofNat 0) mem F = .ok (Int32.ofNat 0, mem) := realloc_null_ok mem F h _ _
  simp (disch := omega) only [«core:zlib/core:zlib/Output::new», «core:zlib/core:zlib/Output::new$unchecked»,
    «core:prelude/numeric.wado/i32::min», «core:zlib/SYMBOL_ROOM», «core:zlib/WINDOW»,
    «core:linear/core:linear/LinearArray<u8>::filled», «core:linear/core:linear/LinearArray<u8>::filled$unchecked»,
    «core:linear/core:linear/LinearArray<u8>::unwritten$unchecked», «core:linear/ALIGN», Builtin.size_of,
    show Bits.width UInt8 = 1 from rfl, hdiv, Builtin.select, i32_lit, i32_le, i32_lt, i32_sub, i32_add, i32_mul,
    GE.ge, Nat.zero_le, decide_true, Bool.true_and, Bool.not_true, Bool.false_eq_true, ↓reduceIte, pure_bind,
    bind_assoc, Nat.zero_mul, beq_self_eq_true, hm]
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
        .ok (({ block := { ptr := Int32.ofNat p, bytes := Int32.ofNat data.size }, len := Int32.ofNat data.size } : Lin),
          mem2) ∧ Copied p data data.size data.size mem1 mem2 := by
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

/-- `input` holds `data`. -/
structure Rep (input : Bytes) (data : ByteArray) : Prop where
  hu : input.used = Int32.ofNat data.size
  hd : ∀ k, k < data.size → input.repr[k]! = data[k]!
  hsz : data.size ≤ input.repr.size
  h30 : data.size < 2 ^ 30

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

end TranslatedInflateZlib
