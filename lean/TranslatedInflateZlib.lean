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

/-! ## The checksum over the output -/

/-- `lowered` views the array through a new live cell. -/
theorem lowered_eq (a : Arr) (mem : Mem) (F : Nat) :
    «core:linear/&core:linear/LinearArray<u8>^core:linear/ListArg<T#core:linear/460>::lowered» a mem F =
      .ok ({ ptr := a.block.ptr, len := a.len, owned_bytes := 0, released := ⟨mem.cells.size⟩, owner := .Some a },
        { mem with cells := mem.cells.push 0 }) := by
  simp only [«core:linear/&core:linear/LinearArray<u8>^core:linear/ListArg<T#core:linear/460>::lowered»,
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

theorem OutG.mono {base base' s : Nat} {S : List (Nat × Nat)} {Fr : Mem → Prop} {bytes : Arr} {out : ByteArray}
    {mem : Mem} (hb : base ≤ base') (h : OutG base s S Fr bytes out mem) : OutG base' s S Fr bytes out mem := by
  obtain ⟨P, B, cap, h1, h2, h3, h4, h5, ⟨hb1, hb2, hb3, hF, hO, hS, bs, bins, fr, k, hh, hfr, hk⟩, hH⟩ := h
  exact ⟨P, B, cap, h1, h2, h3, h4, h5, ⟨hb1, hb2, hb3, hF, hO, hS, bs, bins, fr, k, hh, by omega, hk⟩, hH⟩

/-- The output's array and the heap around it read no cell. -/
theorem OutG.recell {base s : Nat} {S : List (Nat × Nat)} {data : ByteArray} {P n : Nat} {bytes : Arr}
    {out : ByteArray} {mem : Mem} (h : OutG base s S (Holds P data 0 n) bytes out mem) (c : Array Int) :
    OutG base s S (Holds P data 0 n) bytes out { mem with cells := c } := by
  obtain ⟨P, B, cap, h1, h2, h3, h4, h5, ⟨hb1, hb2, hb3, hF, hO, hS, bs, bins, fr, k, hh, hfr, hk⟩, hH⟩ := h
  exact ⟨P, B, cap, h1, h2, h3, h4, h5, ⟨hb1, hb2, hb3, hF, hO, hS, bs, bins, fr, k,
    ⟨hh.core, hh.hoff, hh.hfr, hh.hsz, hh.hpage, hh.hwsz, hh.req, hh.live⟩, hfr, hk⟩, hH⟩

abbrev ZRes := «core:prelude/option.wado/Result<i32,core:zlib/ZlibError>» × Output

/-- What `zlib_at` returns for the zlib stream at the start of `data`, whose
bytes are in the block at `Pi`: the spec's output and the index past the
trailer, within `max`; or an error, `OutputExceedsMax` where the spec succeeds.
The output's array holds what was decoded either way. -/
def ZPost (data : ByteArray) (Pi mx base : Nat) : ZRes → Mem → Prop
  | (.Ok k, o), mem => ∃ out t, zlibAt data 0 = .ok (out, t) ∧ k = Int32.ofNat t ∧ out.size ≤ mx ∧
      o.len = Int32.ofNat out.size ∧ OutG base 0 [(Pi, data.size)] (Holds Pi data 0 data.size) o.bytes out mem
  | (.Err e, o), mem => (∀ r, zlibAt data 0 = .ok r → mx < r.1.size ∧ e = .OutputExceedsMax) ∧
      ∃ out, OutG base 0 [(Pi, data.size)] (Holds Pi data 0 data.size) o.bytes out mem

/-- `zlib_at` decodes the zlib stream at the start of the input as `zlibAt`
does, into a fresh output. -/
theorem zlib_at_reaches (inp : Bytes) (data : ByteArray) (hr : Rep inp data) (linear : Lin) (Pi mx base F : Nat)
    (hlb : linear.block.ptr = Int32.ofNat Pi) (hll : linear.len = Int32.ofNat data.size) (h6 : 6 ≤ data.size)
    (hPi : Pi + data.size < 2 ^ 32) (hmx : mx < 2 ^ 30) (hmem : base + wide 5800 + 8 * (mx + 273) + 1024 < 2 ^ 32)
    (hF : 2 ^ 27 + 33 < F) (hFd : data.size * 8 + 2 ^ 16 < F) :
    Reaches F («core:zlib/zlib_at» (sliceOf inp) linear 0 (newOut mx))
      (OutG base 0 [(Pi, data.size)] (Holds Pi data 0 data.size) (newOut mx).bytes .empty)
      (ZPost data Pi mx (base + wide 5800)) := by
  intro mem hO
  have h30 := hr.h30
  -- `omega` exceeds the recursion depth on this one.
  have hroom : base + 2 * 0 + 1024 + wide 5800 < 2 ^ 32 := Nat.lt_of_le_of_lt (by omega) hmem
  have hds : data.size < 2 ^ 31 := by omega
  have hst : 2 ≤ data.size := by omega
  have hc := UInt8.toNat_lt data[0]!
  have hf := UInt8.toNat_lt data[1]!
  have hlen : «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len» (sliceOf inp) =
      pure (Int32.ofNat data.size) := by
    simp only [«core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len», sliceOf, hr.hu]
    rw [show (Int32.ofNat data.size - 0) = Int32.ofNat data.size from Int32.sub_zero _]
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
  simp only [«core:zlib/zlib_at», hlen, pure_bind]
  simp only [hshort, Bool.false_eq_true, ↓reduceIte, hc0, hc1, pure_bind, hrem, hbad _ (Nat.mod_lt _ (by omega)),
    u8_and_15, hci, hgt, u8_and_32]
  have hO' := OutG.mono (show base ≤ base + wide 5800 by omega) hO
  by_cases hh : HdrOk data[0]!.toNat data[1]!.toNat
  · obtain ⟨h1, h2, h3, h4⟩ := hh
    have hz := zlibAt_run data (by omega) ⟨h1, h2, h3, h4⟩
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
    generalize hw : 2 ^ (data[0]!.toNat / 16 + 8) = w at hz hw15
    refine (?_ : Reaches F _ (OutG base 0 [(Pi, data.size)] (Holds Pi data 0 data.size) (newOut mx).bytes .empty) _)
      mem hO
    have oq : Outq { newOut mx with window := Int32.ofNat w, start := (newOut mx).len } 0 mx w :=
      ⟨rfl, rfl, rfl, by omega, by omega⟩
    have hB0 : (newOut mx).bytes.block.bytes = Int32.ofNat 0 := rfl
    have hl0 : ({ newOut mx with window := Int32.ofNat w } : Output).len = Int32.ofNat 0 := rfl
    have hraw := raw_runs linear data Pi data.size 2 { newOut mx with window := Int32.ofNat w } (newOut mx).bytes
      base 0 mx w F 0 hlb hll (Nat.le_refl _) hPi hds hst hl0 rfl oq (Nat.zero_le _) hB0 hroom hmem hF hFd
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
        obtain ⟨P, B, cap, hb1, hb2, hb3, hb4, hb5, -, hhold⟩ := id hO2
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
      rw [hz] at hzr
      rcases hRb : blocks (data.size * 8 + 1) ⟨data, w⟩ ⟨2 * 8, .empty⟩ with err | ⟨⟨⟩, st⟩
      · rw [hRb] at hzr
        cases hzr
      · rw [hRb] at hE hzr
        obtain ⟨hlt, rfl⟩ := hE
        simp only [bind, Except.bind] at hzr
        rcases hu : u32be data ((st.pos + 7) / 8) with _ | v <;> simp only [hu] at hzr
        · cases hzr
        · split at hzr
          · cases hzr
          · cases hzr
            exact ⟨by simpa using hlt, rfl⟩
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

end TranslatedInflateZlib
