import TranslatedInflateStream
import TranslatedUtf8

/-!
# `InflateStream::decode_whole` decodes a gzip member as `gzipAt` does

The header's parts come first: the fixed ten bytes, then each optional field
FLG names, in RFC 1952's order. Then the blocks, as for a zlib stream, and the
trailer.
-/

open Wado Translated Zlib TranslatedInflateBits TranslatedInflateCodes TranslatedLinear TranslatedInflateBlocks
  TranslatedInflateCopy TranslatedInflateReserve TranslatedInflateGrow TranslatedInflateFast TranslatedInflateNew
  TranslatedInflateStream TranslatedUtf8

namespace TranslatedInflateGzip

/-! ## Copies of the input -/

/-- `List<u8>::internal_loaded` makes the list of the bytes memory holds, one
at a time, and leaves memory as it was. -/
theorem loaded_returns (out : ByteArray) (P F : Nat) (hs : out.size < 2 ^ 30) (hF : out.size < F) :
    Returns F («core:prelude/list.wado/core:prelude/list.wado/List<u8>::internal_loaded» (Int32.ofNat P)
      (Int32.ofNat out.size))
      ({ repr := out.data, used := Int32.ofNat out.size } : «core:prelude/list.wado/List<u8>»)
      (Holds P out 0 out.size) := by
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::internal_loaded», Builtin.size_of,
    array_new_pre out (by omega), pure_bind,
    «core:prelude/range.wado/core:prelude/range.wado/RangeExclusive<i32>^core:prelude/iter.wado/IntoIterator::into_iter»]
  refine Returns.bind (loop_returns _ _ (fun j => (pre out j, TranslatedAdler32.iter j out.size)) out.size F rfl hF
    ?_ ?_) ?_
  · intro j hj
    simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::internal_loaded$loop_1»,
      TranslatedAdler32.next_some j out.size hj (by omega), pure_bind, show Bits.width UInt8 = 1 from rfl, i32_mul,
      Nat.mul_one]
    refine Returns.bind (load_u8_returns P j out 0 out.size F (Nat.zero_le _) hj) ?_
    simp only [«core:prelude/array.wado/Array<u8>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
      set_u8 (pre out j) j out[j]! (by rw [pre_size]; exact hj) (by omega), pure_bind, pre_set]
    exact Returns.pure _ _ _
  · simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u8>::internal_loaded$loop_1»,
      TranslatedAdler32.next_none out.size (by omega), pure_bind]
    exact Returns.pure _ _ _
  · simp only [pre_full]
    exact Returns.pure _ _ _

/-- The bytes from `a` to `b` of what memory holds at `P`, at `P + a`. -/
theorem holds_extract {P a b : Nat} {data : ByteArray} {mem : Mem} (h : Holds P data 0 data.size mem) (hab : a ≤ b)
    (hb : b ≤ data.size) : Holds (P + a) (data.extract a b) 0 (data.extract a b).size mem := by
  obtain ⟨h1, h2, h3⟩ := h
  have hs : (data.extract a b).size = b - a := by simp; omega
  refine ⟨by omega, by omega, fun k _ hk => ?_⟩
  rw [hs] at hk
  rw [show P + a + k = P + (a + k) by omega, extract_get! _ _ _ _ (by omega)]
  exact h3 _ (Nat.zero_le _) (by omega)

/-- `m` reads memory `H` holds of, leaves it as it was, and answers a value `P`
holds of. -/
def Reads (F : Nat) (m : M α) (H : Mem → Prop) (P : α → Prop) : Prop :=
  ∀ m0, H m0 → Reaches F m (· = m0) fun a mem => mem = m0 ∧ P a

theorem Reads.of_keeps {F : Nat} {m : M α} {H : Mem → Prop} {P : α → Prop} (h : Keeps F m P) : Reads F m H P :=
  fun m0 _ => h m0

theorem Reads.of_returns {F : Nat} {m : M α} {a : α} {H : Mem → Prop} {P : α → Prop} (h : Returns F m a H)
    (hp : P a) : Reads F m H P :=
  fun _ hm => Reaches.of_returns h (fun _ e => e ▸ hm) fun _ e => ⟨e, hp⟩

theorem Reads.bind {F : Nat} {m : M α} {f : α → M β} {H : Mem → Prop} {P : α → Prop} {Q : β → Prop}
    (h1 : Reads F m H P) (h2 : ∀ a, P a → Reads F (f a) H Q) : Reads F (m >>= f) H Q := fun m0 hm =>
  Reaches.bind (h1 m0 hm) fun a mem hq => h2 a hq.2 m0 hm mem hq.1

section
variable {input : Input} {data : ByteArray} {Pi F : Nat}

/-- `to_list_of` copies the bytes from `a` to `b` of an array of `L` bytes that
starts with `data` into a list. -/
theorem to_list_of_returns {L : Nat} (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat L)
    (hL : data.size ≤ L) (hL31 : L < 2 ^ 31) {a b : Nat} (hab : a ≤ b) (hb : b ≤ data.size) (hds : data.size < 2 ^ 30)
    (hF : data.size < F) :
    Returns F («core:linear/core:linear/LinearArray<u8>::to_list_of<u8>» input (Int32.ofNat a) (Int32.ofNat b))
      ({ repr := (data.extract a b).data, used := Int32.ofNat (b - a) } : «core:prelude/list.wado/List<u8>»)
      (Holds Pi data 0 data.size) := by
  have hs : (data.extract a b).size = b - a := by simp; omega
  intro mem hm
  have hl := loaded_returns (data.extract a b) (Pi + a) F (by omega) (by omega) mem (holds_extract hm hab hb)
  rw [hs] at hl
  wado_step [«core:linear/core:linear/LinearArray<u8>::to_list_of<u8>»,
    «core:linear/core:linear/LinearArray<u8>::to_list_of$unchecked<u8>», «core:linear/core:linear/LinearArray<u8>::len»,
    Builtin.size_of, hil, hpi, show Bits.width UInt8 = 1 from rfl, i32_div, i32_rem]
  rw [Nat.div_one]
  exact hl

/-- The header's text at `a`, `len` bytes, as a `String` holding its bytes. -/
def textOf (data : ByteArray) (a len : Nat) : «core:prelude/string.wado/String» :=
  { repr := (data.extract a (a + len)).data, used := Int32.ofNat len }

theorem append_returns (out : ByteArray) (P F : Nat) (hs : out.size < 2 ^ 30) (hF : out.size < F) :
    Returns F («core:prelude/string.wado/core:prelude/string.wado/String::internal_append_from_memory»
      { repr := pre out 0, used := 0 } (Int32.ofNat P) (Int32.ofNat out.size))
      ((), { repr := out.data, used := Int32.ofNat out.size }) (Holds P out 0 out.size) := by
  rw [«core:prelude/string.wado/core:prelude/string.wado/String::internal_append_from_memory»]
  by_cases h0 : out.size = 0
  · have e : pre out 0 = out.data := by rw [← pre_full, h0]
    simp only [h0, e]
    exact Returns.pure _ _ _
  · wado_step [h0, «core:prelude/string.wado/core:prelude/string.wado/String::internal_reserve_uninit»,
      «core:prelude/array.wado/Array<u8>::len», Builtin.array_len, pre_size]
    exact Returns.bind (into_gc_returns out P F hs hF) (Returns.pure _ _ _)

theorem to_string_of_reads (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size)
    {a len : Nat} (hb : a + len ≤ data.size) (hds : data.size < 2 ^ 30) (hF : data.size + 4 < F) :
    Reads F («core:linear/core:linear/LinearArray<u8>::to_string_of» input (Int32.ofNat a) (Int32.ofNat (a + len)))
      (Holds Pi data 0 data.size) fun r =>
        (∀ t, r = .Ok t → t = textOf data a len) ∧
          (Utf8.ValidAll (data.extract a (a + len)) → r = .Ok (textOf data a len)) := by
  have hs : (data.extract a (a + len)).size = len := by simp; omega
  have hn := array_new_pre (data.extract a (a + len)) (by omega)
  have hy := append_returns (data.extract a (a + len)) (Pi + a) F (by omega) (by omega)
  rw [hs] at hn hy
  rw [«core:linear/core:linear/LinearArray<u8>::to_string_of»,
    «core:linear/core:linear/LinearArray<u8>::to_string_of$unchecked»]
  wado_step [«core:linear/core:linear/LinearArray<u8>::len», hil, hpi,
    «core:prelude/string.wado/core:prelude/string.wado/String::with_capacity», i32_add, i32_sub,
    Nat.add_sub_cancel_left, hn]
  have hH : ∀ mem, Holds Pi data 0 data.size mem → Holds (Pi + a) (data.extract a (a + len)) 0 len mem := fun _ h => by
    have := holds_extract h (Nat.le_add_right a len) hb
    rwa [hs] at this
  refine Reads.bind (Reads.of_returns (P := (· = _)) (hy.mono hH) rfl) ?_
  rintro _ rfl
  have hk : Keeps F («core:prelude/string.wado/core:prelude/string.wado/String::utf8_valid_prefix»
      (sl (data.extract a (a + len)).data 0 len)) fun p =>
        PrefixOk F (data.extract a (a + len)).data 0 len p ∧
          (Utf8.ValidAll (data.extract a (a + len)) → p = Int32.ofNat (len - 0)) := by
    have hr : len ≤ (data.extract a (a + len)).data.size := by simp; omega
    refine Keeps.and (valid_prefix_err F _ 0 len hr (by omega) (Nat.zero_le _) (by omega)) ?_
    by_cases hv : Utf8.ValidAll (data.extract a (a + len))
    · refine (valid_prefix_valid F _ 0 len hr (by omega) (Nat.zero_le _) (by omega) ?_).mono fun _ h _ => h
      rw [Utf8.ValidAll, hs] at hv
      exact hv
    · exact (valid_prefix_ok F _ 0 len hr (by omega) (Nat.zero_le _) (by omega)).mono fun _ _ h => absurd h hv
  simp only [«core:prelude/bytes.wado/core:prelude/string.wado/String^core:prelude/bytes.wado/AsByteSlice::as_byte_slice»,
    «core:prelude/string.wado/core:prelude/string.wado/String::as_bytes»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_new», pure_bind]
  refine Reads.bind (Reads.of_keeps hk) fun p ⟨hp, hv⟩ => ?_
  simp only [«core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::len», Int32.sub_zero, Nat.sub_zero,
    pure_bind] at hv ⊢
  by_cases he : p = Int32.ofNat len
  · simp only [he, beq_self_eq_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
    exact Reads.of_returns (Returns.pure _ _ _) ⟨fun t e => by cases e; rfl, fun _ => rfl⟩
  · simp only [beq_eq_false_iff_ne.mpr he, Bool.not_false, ↓reduceIte]
    refine Reads.bind (Reads.of_keeps (error_at_ok F _ 0 len hp (by simpa using he) (by omega) (Nat.zero_le _)))
      fun _ _ => Reads.of_returns (Returns.pure _ _ _) ⟨fun _ e => (nomatch e), fun h => absurd (hv h) he⟩

/-- `header_text` returns the header's bytes at `a` as they are, where they are
valid UTF-8. -/
theorem header_text_reads (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size)
    {a len : Nat} (hb : a + len ≤ data.size) (hds : 4 * data.size + 8 < 2 ^ 30) (hF : data.size + 4 < F) :
    Reads F («core:deflate/header_text» input (Int32.ofNat a) (Int32.ofNat len)) (Holds Pi data 0 data.size)
      fun s => Utf8.ValidAll (data.extract a (a + len)) → s = textOf data a len := by
  rw [«core:deflate/header_text», i32_add]
  refine Reads.bind (to_string_of_reads hpi hil hb (by omega) hF) fun r ⟨hok, hv⟩ => ?_
  cases r with
  | Ok t => exact Reads.of_returns (Returns.pure _ _ _) fun _ => hok t rfl
  | Err e =>
    have hr : a + len - a ≤ (data.extract a (a + len)).data.size := by simp; omega
    refine Reads.bind (Reads.of_returns (P := (· = _)) (to_list_of_returns hpi hil (Nat.le_refl _) (by omega)
      (Nat.le_add_right a len) hb (by omega) (by omega)) rfl) ?_
    rintro _ rfl
    simp only [«core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList^core:prelude/bytes.wado/AsByteSlice::as_byte_slice»,
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/slice.wado/AsSlice::as_slice»,
      «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_new», pure_bind]
    exact Reads.of_keeps ((from_utf8_lossy_ok F _ 0 (a + len - a) hr (Nat.zero_le _) (by omega) (by omega)).mono
      fun _ _ h => nomatch hv h)

end

/-! ## The member's start -/

theorem u8_and_ne (x c : UInt8) : (x &&& c != 0) = !decide (x.toNat &&& c.toNat = 0) := by
  have : (x &&& c).toNat = x.toNat &&& c.toNat := UInt8.toNat_and _ _
  by_cases h : x.toNat &&& c.toNat = 0
  · have e : x &&& c = 0 := UInt8.toNat_inj.mp (by rw [this, h]; rfl)
    simp [e, h]
  · have e : x &&& c ≠ 0 := fun e => h (by rw [← this, e]; rfl)
    simp [e, h]

theorem u8_ne (x c : UInt8) : (x != c) = !decide (x.toNat = c.toNat) := by
  by_cases h : x.toNat = c.toNat
  · simp [UInt8.toNat_inj.mp h]
  · simp only [h, decide_false, Bool.not_false, bne_iff_ne, ne_eq]
    exact fun e => h (congrArg UInt8.toNat e)

theorem cast_u32_u8 (n : Nat) : (Wado.cast (UInt32.ofNat n) : UInt8) = UInt8.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt8.ofInt, UInt32.toNat_ofNat']
  apply UInt8.toNat_inj.mp
  simp
  omega

/-- The bytes of the four at `t`, as `read_header` takes them apart. -/
theorem lev4_bytes (data : ByteArray) (t : Nat) :
    (Wado.cast (UInt32.ofNat (lev data t 4)) : UInt8) = data[t]! ∧
      (Wado.cast (UInt32.ofNat (lev data t 4) >>> (8 : UInt32)) : UInt8) = data[t + 1]! ∧
      (Wado.cast (UInt32.ofNat (lev data t 4) >>> (16 : UInt32)) : UInt8) = data[t + 2]! ∧
      (Wado.cast (UInt32.ofNat (lev data t 4) >>> (24 : UInt32)) : UInt8) = data[t + 3]! := by
  have h0 := data[t]!.toNat_lt
  have h1 := data[t + 1]!.toNat_lt
  have h2 := data[t + 2]!.toNat_lt
  have h3 := data[t + 3]!.toNat_lt
  have hl : lev data t 4 < 2 ^ 32 := by rw [lev_four]; omega
  rw [show (8 : UInt32) = UInt32.ofNat 8 from rfl, show (16 : UInt32) = UInt32.ofNat 16 from rfl,
    show (24 : UInt32) = UInt32.ofNat 24 from rfl, u32_shr _ _ hl (by decide), u32_shr _ _ hl (by decide),
    u32_shr _ _ hl (by decide), cast_u32_u8, cast_u32_u8, cast_u32_u8, cast_u32_u8, lev_four]
  refine ⟨?_, ?_, ?_, ?_⟩ <;> apply UInt8.toNat_inj.mp <;> simp only [UInt8.toNat_ofNat'] <;> omega

/-- RFC 1952's checks on a member's first four bytes. -/
def MemberOk (data : ByteArray) (t : Nat) : Prop :=
  data[t]!.toNat = 31 ∧ data[t + 1]!.toNat = 139 ∧ data[t + 2]!.toNat = 8 ∧ data[t + 3]!.toNat &&& 224 = 0

instance (data : ByteArray) (t : Nat) : Decidable (MemberOk data t) := by unfold MemberOk; infer_instance

theorem check_member_eq (data : ByteArray) (t : Nat) : ∃ r,
    «core:deflate/check_member_start» data[t]! data[t + 1]! data[t + 2]! data[t + 3]! = pure r ∧
    (MemberOk data t → r = .Ok) ∧ (¬ MemberOk data t → ∃ e, r = .Err e ∧ e ≠ .TruncatedDeflateData) := by
  simp only [«core:deflate/check_member_start», «core:deflate/GZIP_MAGIC1», «core:deflate/GZIP_MAGIC2»,
    «core:deflate/GZIP_FRESERVED», pure_bind, u8_ne, UInt8.toNat_and]
  by_cases h1 : data[t]!.toNat = 31 <;> by_cases h2 : data[t + 1]!.toNat = 139 <;>
    by_cases h3 : data[t + 2]!.toNat = 8 <;> by_cases h4 : data[t + 3]!.toNat &&& 224 = 0 <;>
    simp only [h1, h2, h3, h4, show (31 : UInt8).toNat = 31 from rfl, show (139 : UInt8).toNat = 139 from rfl,
      show (8 : UInt8).toNat = 8 from rfl, show (224 : UInt8).toNat = 224 from rfl,
      show (0 : UInt8).toNat = 0 from rfl, decide_true, decide_false, Bool.not_true, Bool.not_false,
      Bool.false_eq_true, ↓reduceIte] <;>
    first
      | exact ⟨_, rfl, fun _ => rfl, fun h => absurd ⟨h1, h2, h3, h4⟩ h⟩
      | exact ⟨_, rfl, fun ⟨_, _, _, _⟩ => by contradiction, fun _ => ⟨_, rfl, fun h => nomatch h⟩⟩

theorem gzipFlags_ok (data : ByteArray) (t : Nat) (ht : t + 4 ≤ data.size) (h : MemberOk data t) :
    gzipFlags data t = .ok data[t + 3]!.toNat := by
  obtain ⟨h1, h2, h3, h4⟩ := h
  simp only [gzipFlags, byteAt, show t < data.size by omega, show t + 1 < data.size by omega,
    show t + 2 < data.size by omega, show t + 3 < data.size by omega, dite_true, ← getElem!_pos, h1, h2, h3]
  simp [bind, Except.bind, h4, pure, Except.pure]

theorem gzipFlags_bad (data : ByteArray) (t : Nat) (ht : t + 4 ≤ data.size) (h : ¬ MemberOk data t) (f) :
    gzipFlags data t ≠ .ok f := by
  simp only [gzipFlags, byteAt, show t < data.size by omega, show t + 1 < data.size by omega,
    show t + 2 < data.size by omega, show t + 3 < data.size by omega, dite_true, ← getElem!_pos]
  unfold MemberOk at h
  by_cases h1 : data[t]!.toNat = 31 <;> by_cases h2 : data[t + 1]!.toNat = 139 <;>
    by_cases h3 : data[t + 2]!.toNat = 8 <;> by_cases h4 : data[t + 3]!.toNat &&& 224 = 0 <;>
    simp_all [bind, Except.bind, throw, throwThe, MonadExceptOf.throw]

/-- The header past FLG: FTEXT and FHCRC, where the stream keeps the header. -/
def withFlags (w : «core:deflate/GzipHeader») (K : Bool) (fl : UInt8) : «core:deflate/GzipHeader» :=
  if K then { w with text := fl &&& 1 != 0, hcrc := fl &&& 2 != 0 } else w

/-- `read_header` on a gzip member at `t`: its first four bytes checked as the
spec checks them. -/
theorem read_header_gzip {input : Input} {data : ByteArray} {Pi F : Nat} (hpi : input.block.ptr = Int32.ofNat Pi)
    (hil : input.len = Int32.ofNat data.size) (z : IS) {t : Nat} (hf : z.format = .Gzip)
    (hn : z.state.next = Int32.ofNat t) (he : z.state.«end» = Int32.ofNat data.size) (ht : t + 4 ≤ data.size)
    (hds : data.size < 2 ^ 31) :
    ∃ r, Returns F («core:deflate/core:deflate/InflateStream::read_header» z input) r (Holds Pi data 0 data.size) ∧
      (MemberOk data t → r = (.Ok (.Counted (0, 6, data[t + 3]!)),
        { skip z 4 with header := withFlags z.header z.keeps_header data[t + 3]! })) ∧
      (¬ MemberOk data t → ∃ e, r = (.Err e, skip z 4) ∧ e ≠ .TruncatedDeflateData) := by
  obtain ⟨r, hr1, hok, hbad⟩ := check_member_eq data t
  have hfz : (z.format == .Zlib) = false := by rw [hf]; rfl
  obtain ⟨b0, b1, b2, b3⟩ := lev4_bytes data t
  have hstart : ∀ mem, Holds Pi data 0 data.size mem →
      «core:deflate/core:deflate/InflateStream::read_header» z input mem F =
        ((match r with
          | .Ok => do
            let z' : IS := if (skip z 4).keeps_header then
              { skip z 4 with header := { (skip z 4).header with
                text := (data[t + 3]! &&& 1) != 0, hcrc := (data[t + 3]! &&& 2) != 0 } }
              else skip z 4
            pure ((.Ok (.Counted (0, 6, data[t + 3]!)) : RP), z')
          | .Err e => pure (.Err e, skip z 4)) : M (RP × IS)) mem F := by
    intro mem hm
    simp only [«core:deflate/core:deflate/InflateStream::read_header», hfz, Bool.false_eq_true, ↓reduceIte]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (take_u32 hpi hil z hn he ht hds mem hm)]
    simp only [b0, b1, b2, b3, hr1, pure_bind, «core:deflate/GZIP_FTEXT», «core:deflate/GZIP_FHCRC»]
    rcases r with _ | e
    · by_cases hk : (skip z 4).keeps_header = true <;> simp [hk]
    · rfl
  by_cases hm : MemberOk data t
  · obtain rfl := hok hm
    refine ⟨_, fun mem h => (hstart mem h).trans ?_, fun _ => rfl, fun h => absurd hm h⟩
    by_cases hk : z.keeps_header = true
    · simp only [skip, hk, ↓reduceIte, withFlags]; rfl
    · simp only [skip, hk, Bool.false_eq_true, ↓reduceIte, withFlags]; rfl
  · obtain ⟨e, rfl, hne⟩ := hbad hm
    exact ⟨_, fun mem h => (hstart mem h).trans rfl, fun h => absurd h hm, fun _ => ⟨e, rfl, hne⟩⟩

/-! ## A field kept -/

section
variable {input : Input} {data : ByteArray} {Pi F : Nat}

/-- MTIME and OS, from the six bytes at `p`. -/
def withTime (data : ByteArray) (w : «core:deflate/GzipHeader») (p : Nat) : «core:deflate/GzipHeader» :=
  { w with time := UInt32.ofNat (lev data p 4), os := Int32.ofNat data[p + 5]!.toNat }

/-- The stream with its header changed where it keeps one. -/
def kept (z : IS) (w : «core:deflate/GzipHeader») : IS := if z.keeps_header then { z with header := w } else z

theorem keep_off (z : IS) (hk : z.keeps_header = false) (f : UInt8) (a l : Int32) :
    «core:deflate/core:deflate/InflateStream::keep_field» z input f a l = pure ((), z) := by
  simp [«core:deflate/core:deflate/InflateStream::keep_field», hk]

theorem keep_time (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) (z : IS)
    {p : Nat} (hp : p + 6 ≤ data.size) (hds : data.size < 2 ^ 31) (l : Int32) :
    Returns F («core:deflate/core:deflate/InflateStream::keep_field» z input 0 (Int32.ofNat p) l)
      ((), kept z (withTime data z.header p)) (Holds Pi data 0 data.size) := by
  cases hk : z.keeps_header
  · simp only [keep_off z hk, kept, hk, Bool.false_eq_true, ↓reduceIte]; exact Returns.pure _ _ _
  have e : «core:linear/core:linear/LinearArray<u8>::load_at<u32>» input (Int32.ofNat p) =
      Builtin.load (Int32.ofNat Pi + Int32.ofNat p) := by
    wado_step [«core:linear/core:linear/LinearArray<u8>::load_at<u32>»,
      «core:linear/core:linear/LinearArray<u8>::load_at$unchecked<u32>», «core:linear/core:linear/LinearArray<u8>::len»,
      Builtin.size_of, hil, hpi, show Bits.width UInt32 = 4 from rfl]
  simp only [«core:deflate/core:deflate/InflateStream::keep_field», hk, Bool.not_true, Bool.false_eq_true,
    ↓reduceIte, show ((0 : UInt8) == 0) = true from rfl, e,
    show Int32.ofNat p + 5 = Int32.ofNat (p + 5) from i32_add p 5]
  refine Returns.bind (load_returns (α := UInt32) Pi p data 0 data.size F (Nat.zero_le _)
    (by rw [show Bits.width UInt32 = 4 from rfl]; omega) (by decide)) ?_
  refine Returns.bind (at_ok input Pi data (p + 5) F hpi hil hds (by omega)) ?_
  simp only [kept, hk, ↓reduceIte, withTime, cast_u8_i32]
  exact Returns.pure _ _ _

theorem keep_extra (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) (z : IS)
    {p len : Nat} (hp : p + len ≤ data.size) (hds : data.size < 2 ^ 30) (hF : data.size < F) :
    Returns F («core:deflate/core:deflate/InflateStream::keep_field» z input 4 (Int32.ofNat p) (Int32.ofNat len))
      ((), kept z { z.header with extra := { repr := (data.extract p (p + len)).data, used := Int32.ofNat len } })
      (Holds Pi data 0 data.size) := by
  cases hk : z.keeps_header
  · simp only [keep_off z hk, kept, hk, Bool.false_eq_true, ↓reduceIte]; exact Returns.pure _ _ _
  simp only [«core:deflate/core:deflate/InflateStream::keep_field», hk, Bool.not_true, Bool.false_eq_true,
    ↓reduceIte, show ((4 : UInt8) == 0) = false from rfl, «core:deflate/GZIP_FEXTRA», pure_bind,
    show ((4 : UInt8) == 4) = true from rfl, i32_add]
  have h := to_list_of_returns (F := F) hpi hil (Nat.le_refl _) (by omega) (Nat.le_add_right p len) hp hds hF
  rw [Nat.add_sub_cancel_left] at h
  refine Returns.bind h ?_
  simp only [kept, hk, ↓reduceIte]
  exact Returns.pure _ _ _

/-- FNAME or FCOMMENT kept: the header's text at `p` where it is UTF-8. -/
def TextKept (data : ByteArray) (z : IS) (p len : Nat) (set : «core:prelude/string.wado/String» → IS) (z' : IS) :
    Prop :=
  if z.keeps_header then ∃ s, z' = set s ∧ (Utf8.ValidAll (data.extract p (p + len)) → s = textOf data p len)
  else z' = z

theorem keep_name (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) (z : IS)
    {p len : Nat} (hp : p + len ≤ data.size) (hds : 4 * data.size + 8 < 2 ^ 30) (hF : data.size + 4 < F) :
    Reads F («core:deflate/core:deflate/InflateStream::keep_field» z input 8 (Int32.ofNat p) (Int32.ofNat len))
      (Holds Pi data 0 data.size)
      fun r => TextKept data z p len (fun s => { z with header := { z.header with name := s } }) r.2 := by
  cases hk : z.keeps_header
  · simp only [keep_off z hk, TextKept, hk, Bool.false_eq_true, ↓reduceIte]
    exact Reads.of_returns (Returns.pure _ _ _) rfl
  simp only [«core:deflate/core:deflate/InflateStream::keep_field», hk, Bool.not_true, Bool.false_eq_true,
    ↓reduceIte, show ((8 : UInt8) == 0) = false from rfl, «core:deflate/GZIP_FEXTRA», «core:deflate/GZIP_FNAME»,
    pure_bind, show ((8 : UInt8) == 4) = false from rfl, show ((8 : UInt8) == 8) = true from rfl]
  refine Reads.bind (header_text_reads hpi hil hp hds hF) fun s hs => ?_
  simp only [TextKept, hk, ↓reduceIte]
  exact Reads.of_returns (Returns.pure _ _ _) ⟨s, rfl, hs⟩

theorem keep_comment (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) (z : IS)
    {p len : Nat} (hp : p + len ≤ data.size) (hds : 4 * data.size + 8 < 2 ^ 30) (hF : data.size + 4 < F) :
    Reads F («core:deflate/core:deflate/InflateStream::keep_field» z input 16 (Int32.ofNat p) (Int32.ofNat len))
      (Holds Pi data 0 data.size)
      fun r => TextKept data z p len (fun s => { z with header := { z.header with comment := s } }) r.2 := by
  cases hk : z.keeps_header
  · simp only [keep_off z hk, TextKept, hk, Bool.false_eq_true, ↓reduceIte]
    exact Reads.of_returns (Returns.pure _ _ _) rfl
  simp only [«core:deflate/core:deflate/InflateStream::keep_field», hk, Bool.not_true, Bool.false_eq_true,
    ↓reduceIte, show ((16 : UInt8) == 0) = false from rfl, «core:deflate/GZIP_FEXTRA», «core:deflate/GZIP_FNAME»,
    «core:deflate/GZIP_FCOMMENT», pure_bind, show ((16 : UInt8) == 4) = false from rfl,
    show ((16 : UInt8) == 8) = false from rfl, show ((16 : UInt8) == 16) = true from rfl]
  refine Reads.bind (header_text_reads hpi hil hp hds hF) fun s hs => ?_
  simp only [TextKept, hk, ↓reduceIte]
  exact Reads.of_returns (Returns.pure _ _ _) ⟨s, rfl, hs⟩

theorem keep_crc (z : IS) (a l : Int32) :
    «core:deflate/core:deflate/InflateStream::keep_field» z input 2 a l = pure ((), z) := by
  cases hk : z.keeps_header
  · exact keep_off z hk 2 a l
  · simp [«core:deflate/core:deflate/InflateStream::keep_field», hk, «core:deflate/GZIP_FEXTRA»,
      «core:deflate/GZIP_FNAME», «core:deflate/GZIP_FCOMMENT»]

/-! ## A field's end -/

/-- The first zero byte from `p`, or the input's end. -/
theorem zero_scan (data : ByteArray) : ∀ n p, data.size - p = n → p ≤ data.size → ∃ k, p ≤ k ∧ k ≤ data.size ∧
    (∀ i, p ≤ i → i < k → data[i]!.toNat ≠ 0) ∧ (k < data.size → data[k]!.toNat = 0) := by
  intro n
  induction n with
  | zero => intro p hn hp; exact ⟨p, Nat.le_refl _, hp, fun i h1 h2 => absurd h2 (by omega), fun h => absurd h (by omega)⟩
  | succ n ih =>
    intro p hn hp
    by_cases h0 : data[p]!.toNat = 0
    · exact ⟨p, Nat.le_refl _, hp, fun i h1 h2 => absurd h2 (by omega), fun _ => h0⟩
    · obtain ⟨k, h1, h2, h3, h4⟩ := ih (p + 1) (by omega) (by omega)
      refine ⟨k, by omega, h2, fun i hi hk => ?_, h4⟩
      by_cases e : i = p
      · exact e ▸ h0
      · exact h3 i (by omega) hk

theorem u8_ne_zero (x : UInt8) : (x != 0) = !decide (x.toNat = 0) := u8_ne x 0

/-- `decode_parts`'s scan from `p` stops at `k`, the first zero byte or the
input's end. -/
theorem scan_returns (hpi : input.block.ptr = Int32.ofNat Pi) (z : IS) (he : z.state.«end» = Int32.ofNat data.size)
    {p k : Nat} (hpk : p ≤ k) (hk : k ≤ data.size) (hz : ∀ i, p ≤ i → i < k → data[i]!.toNat ≠ 0)
    (hend : k < data.size → data[k]!.toNat = 0) (hds : data.size < 2 ^ 31) (hF : data.size < F) :
    Returns F (Wado.loop (Int32.ofNat p) («core:deflate/core:deflate/InflateStream::decode_parts$loop_2» z input))
      (0, Int32.ofNat k) (Holds Pi data 0 data.size) := by
  have h := loop_returns (H := Holds Pi data 0 data.size) (Int32.ofNat p)
    («core:deflate/core:deflate/InflateStream::decode_parts$loop_2» z input) (fun i => Int32.ofNat (p + i)) (k - p) F
    (by simp) (by omega) ?_ ?_
  · rwa [show p + (k - p) = k by omega] at h
  · intro i hi
    simp only [«core:deflate/core:deflate/InflateStream::decode_parts$loop_2», he,
      i32_lt _ _ (show p + i < 2 ^ 31 by omega) hds, show p + i < data.size by omega, decide_true, ↓reduceIte,
      bind_assoc]
    refine Returns.bind (input_at_returns data input Pi (p + i) F hpi (by omega)) ?_
    simp only [u8_ne_zero, hz (p + i) (by omega) (by omega), decide_false, Bool.not_false, Bool.not_true,
      Bool.false_eq_true, ↓reduceIte, pure_bind, show (1 : Int32) = Int32.ofNat 1 from rfl, i32_add]
    exact Returns.pure _ _ _
  · rw [show p + (k - p) = k by omega]
    by_cases hks : k < data.size
    · simp only [«core:deflate/core:deflate/InflateStream::decode_parts$loop_2», he,
        i32_lt _ _ (show k < 2 ^ 31 by omega) hds, hks, decide_true, ↓reduceIte, bind_assoc]
      refine Returns.bind (input_at_returns data input Pi k F hpi hks) ?_
      simp only [u8_ne_zero, hend hks, decide_true, Bool.not_true, Bool.not_false, ↓reduceIte, pure_bind]
      exact Returns.pure _ _ _
    · simp only [«core:deflate/core:deflate/InflateStream::decode_parts$loop_2», he,
        i32_lt _ _ (show k < 2 ^ 31 by omega) hds, hks, decide_false, Bool.false_eq_true, ↓reduceIte,
        Bool.not_false, pure_bind]
      exact Returns.pure _ _ _

/-! ## The header's passes -/

/-- The stream `z0` at `p` in the header, in part `pt`, with header `w`. -/
def hz (z0 : IS) (p : Nat) (pt : Part) (w : «core:deflate/GzipHeader») : IS :=
  { z0 with state := { z0.state with next := Int32.ofNat p }, part := pt, header := w }

theorem skip_hz (z0 : IS) (p n : Nat) (pt : Part) (w : «core:deflate/GzipHeader») :
    skip (hz z0 p pt w) (Int32.ofNat n) = hz z0 (p + n) pt w := by
  simp only [skip, hz, i32_add]

theorem kept_hz (z0 : IS) (p : Nat) (pt : Part) (w w' : «core:deflate/GzipHeader») :
    kept (hz z0 p pt w) w' = hz z0 p pt (if z0.keeps_header then w' else w) := by
  unfold kept hz
  cases z0.keeps_header <;> rfl

/-- A pass that reads memory `H` holds of, then the loop from where it went. -/
theorem pass_reads {G : Nat} (hG : 1 ≤ G) {s : IS × RU} {m0 : Mem} {H : Mem → Prop} (hm : H m0)
    {Pr : Step (IS × RU) → Prop} {Q : Nat × (IS × RU) → Mem → Prop} (h : Reads F (parts input s) H Pr)
    (hk : ∀ r, Pr r → match r with
      | .next s' => Reaches F (loopN (parts input) (G - 1) s') (· = m0) Q
      | .done e z => Q (e, z) m0) :
    Reaches F (loopN (parts input) G s) (· = m0) Q := by
  refine loopN_step' hG (S' := fun s' m => m = m0 ∧ Reaches F (loopN (parts input) (G - 1) s') (· = m0) Q) ?_ ?_
  · intro mem hmem
    obtain ⟨r, mem', e, hm', hr⟩ := h m0 hm mem hmem
    refine ⟨r, mem', e, ?_⟩
    have := hk r hr
    cases r with
    | next s' => exact ⟨hm', this⟩
    | done e z => exact hm' ▸ this
  · rintro s' mem ⟨rfl, h⟩
    exact h mem rfl

/-- The Counted pass: the field's bytes all in the input, or as many as are. -/
theorem parts_counted (z0 : IS) (he : z0.state.«end» = Int32.ofNat data.size) {p len : Nat} (hp : p ≤ data.size)
    (hl : len < 2 ^ 31) (hds : data.size < 2 ^ 31) (f fl : UInt8) (w : «core:deflate/GzipHeader») (r : RU) :
    parts input (hz z0 p (.Counted (f, Int32.ofNat len, fl)) w, r) =
      if p + len ≤ data.size then
        «core:deflate/core:deflate/InflateStream::keep_field» (hz z0 (p + len) (.Counted (f, Int32.ofNat len, fl)) w)
            input f (Int32.ofNat p) (Int32.ofNat len) >>= fun x => pure (.next ({ x.2 with part := .Fields fl }, r))
      else pure (.done 1 (hz z0 data.size (.Counted (f, Int32.ofNat len - Int32.ofNat (data.size - p), fl)) w,
        .Err .TruncatedDeflateData)) := by
  simp only [parts, «core:deflate/core:deflate/InflateStream::decode_parts$loop_1», hz, he,
    i32_sub _ _ hp, TranslatedStep.i32_min len (data.size - p) hl (by omega), pure_bind, i32_add,
    i32_lt _ _ (show min len (data.size - p) < 2 ^ 31 by omega) hl]
  by_cases h : p + len ≤ data.size
  · simp only [h, ↓reduceIte, show min len (data.size - p) = len by omega, Nat.lt_irrefl, decide_false,
      Bool.false_eq_true]
  · simp only [h, ↓reduceIte, show min len (data.size - p) = data.size - p by omega,
      show data.size - p < len by omega, decide_true, show p + (data.size - p) = data.size by omega]

/-! ### `open_field`, by the first field FLG still names -/

theorem open_extra (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) (z : IS)
    {p : Nat} (hn : z.state.next = Int32.ofNat p) (he : z.state.«end» = Int32.ofNat data.size)
    (hp : p + 2 ≤ data.size) (hds : data.size < 2 ^ 31) {fl : UInt8} (h4 : fl.toNat &&& 4 ≠ 0) :
    Returns F («core:deflate/core:deflate/InflateStream::open_field» z input fl)
      (.Ok (.Counted (4, Int32.ofNat (lev data p 2), fl &&& ~~~4)), skip z 2) (Holds Pi data 0 data.size) := by
  intro mem hm
  have hv : lev data p 2 < 2 ^ 16 := by rw [lev_two]; have := data[p]!.toNat_lt; have := data[p + 1]!.toNat_lt; omega
  simp only [«core:deflate/core:deflate/InflateStream::open_field», «core:deflate/GZIP_FEXTRA», pure_bind,
    u8_and_ne, show (4 : UInt8).toNat = 4 from rfl, h4, decide_false, Bool.not_false, ↓reduceIte]
  rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (take_u16 hpi hil z hn he hp hds mem hm)]
  simp only [TranslatedInflateTableRun.cast_u16_i32, UInt16.toNat_ofNat', Nat.mod_eq_of_lt hv]
  rfl

theorem open_extra_short (z : IS) {p : Nat} (hn : z.state.next = Int32.ofNat p)
    (he : z.state.«end» = Int32.ofNat data.size) (hp : p ≤ data.size) (hs : data.size < p + 2)
    (hds : data.size < 2 ^ 31) {fl : UInt8} (h4 : fl.toNat &&& 4 ≠ 0) :
    «core:deflate/core:deflate/InflateStream::open_field» z input fl = pure (.Err .TruncatedDeflateData, z) := by
  simp only [«core:deflate/core:deflate/InflateStream::open_field», «core:deflate/GZIP_FEXTRA», pure_bind,
    u8_and_ne, show (4 : UInt8).toNat = 4 from rfl, h4, decide_false, Bool.not_false, ↓reduceIte,
    take_u16_short z hn he hp hs hds]

theorem open_name (z : IS) {fl : UInt8} (h4 : fl.toNat &&& 4 = 0) (h8 : fl.toNat &&& 8 ≠ 0) :
    «core:deflate/core:deflate/InflateStream::open_field» z input fl = pure (.Ok (.Terminated (8, fl &&& ~~~8)), z) := by
  simp [«core:deflate/core:deflate/InflateStream::open_field», «core:deflate/GZIP_FEXTRA», «core:deflate/GZIP_FNAME»,
    u8_and_ne, show (4 : UInt8).toNat = 4 from rfl, show (8 : UInt8).toNat = 8 from rfl, h4, h8]

theorem open_comment (z : IS) {fl : UInt8} (h4 : fl.toNat &&& 4 = 0) (h8 : fl.toNat &&& 8 = 0)
    (h16 : fl.toNat &&& 16 ≠ 0) :
    «core:deflate/core:deflate/InflateStream::open_field» z input fl =
      pure (.Ok (.Terminated (16, fl &&& ~~~16)), z) := by
  simp [«core:deflate/core:deflate/InflateStream::open_field», «core:deflate/GZIP_FEXTRA», «core:deflate/GZIP_FNAME»,
    «core:deflate/GZIP_FCOMMENT», u8_and_ne, show (4 : UInt8).toNat = 4 from rfl,
    show (8 : UInt8).toNat = 8 from rfl, show (16 : UInt8).toNat = 16 from rfl, h4, h8, h16]

theorem open_crc (z : IS) {fl : UInt8} (h4 : fl.toNat &&& 4 = 0) (h8 : fl.toNat &&& 8 = 0)
    (h16 : fl.toNat &&& 16 = 0) (h2 : fl.toNat &&& 2 ≠ 0) :
    «core:deflate/core:deflate/InflateStream::open_field» z input fl =
      pure (.Ok (.Counted (2, 2, fl &&& ~~~2)), z) := by
  simp [«core:deflate/core:deflate/InflateStream::open_field», «core:deflate/GZIP_FEXTRA», «core:deflate/GZIP_FNAME»,
    «core:deflate/GZIP_FCOMMENT», «core:deflate/GZIP_FHCRC», u8_and_ne, show (4 : UInt8).toNat = 4 from rfl,
    show (8 : UInt8).toNat = 8 from rfl, show (16 : UInt8).toNat = 16 from rfl, show (2 : UInt8).toNat = 2 from rfl,
    h4, h8, h16, h2]

theorem open_body (z : IS) {fl : UInt8} (h4 : fl.toNat &&& 4 = 0) (h8 : fl.toNat &&& 8 = 0)
    (h16 : fl.toNat &&& 16 = 0) (h2 : fl.toNat &&& 2 = 0) :
    «core:deflate/core:deflate/InflateStream::open_field» z input fl = pure (.Ok .Body, z) := by
  simp [«core:deflate/core:deflate/InflateStream::open_field», «core:deflate/GZIP_FEXTRA», «core:deflate/GZIP_FNAME»,
    «core:deflate/GZIP_FCOMMENT», «core:deflate/GZIP_FHCRC», u8_and_ne, show (4 : UInt8).toNat = 4 from rfl,
    show (8 : UInt8).toNat = 8 from rfl, show (16 : UInt8).toNat = 16 from rfl, show (2 : UInt8).toNat = 2 from rfl,
    h4, h8, h16, h2]

/-- The Terminated pass: past the field's zero byte, or at the input's end
where it has none. -/
theorem parts_terminated (hpi : input.block.ptr = Int32.ofNat Pi) (z0 : IS)
    (he : z0.state.«end» = Int32.ofNat data.size) {p k : Nat} (hpk : p ≤ k) (hk : k ≤ data.size)
    (hnz : ∀ i, p ≤ i → i < k → data[i]!.toNat ≠ 0) (hend : k < data.size → data[k]!.toNat = 0)
    (hds : data.size < 2 ^ 31) (hF : data.size < F) (f fl : UInt8) (w : «core:deflate/GzipHeader») (r : RU)
    {KP : Unit × IS → Prop}
    (hkf : k < data.size → Reads F («core:deflate/core:deflate/InflateStream::keep_field»
      (hz z0 (k + 1) (.Terminated (f, fl)) w) input f (Int32.ofNat p) (Int32.ofNat (k - p)))
      (Holds Pi data 0 data.size) KP) :
    Reads F (parts input (hz z0 p (.Terminated (f, fl)) w, r)) (Holds Pi data 0 data.size) fun res =>
      (k = data.size ∧ res = .done 1 (hz z0 data.size (.Terminated (f, fl)) w, .Err .TruncatedDeflateData)) ∨
      (k < data.size ∧ ∃ x, KP x ∧ res = .next ({ x.2 with part := .Fields fl }, r)) := by
  have hs := scan_returns (F := F) hpi (hz z0 p (.Terminated (f, fl)) w) he hpk hk hnz hend hds hF
  simp only [parts, «core:deflate/core:deflate/InflateStream::decode_parts$loop_1»]
  refine Reads.bind (Reads.of_returns (P := (· = _)) (by simpa only [hz] using hs) rfl) ?_
  rintro _ rfl
  by_cases hks : k = data.size
  · subst hks
    simp only [hz, he, beq_self_eq_true, ↓reduceIte]
    exact Reads.of_returns (Returns.pure _ _ _) (.inl ⟨trivial, rfl⟩)
  · have hne : (Int32.ofNat k == Int32.ofNat data.size) = false := by
      rw [beq_eq_false_iff_ne]
      exact fun e => hks (i32_ofNat_inj e (by omega) (by omega))
    simp only [hz, he, hne, Bool.false_eq_true, ↓reduceIte, show (1 : Int32) = Int32.ofNat 1 from rfl, i32_add,
      i32_sub _ _ hpk]
    refine Reads.bind (P := KP) ?_ fun x hx => Reads.of_returns (Returns.pure _ _ _) (.inr ⟨by omega, x, hx, rfl⟩)
    simpa only [hz, he] using hkf (by omega)

/-! ## The header's stages -/

/-- The header past FLG, MTIME and OS. -/
def hdr1 (data : ByteArray) (t : Nat) (z0 : IS) : «core:deflate/GzipHeader» :=
  if z0.keeps_header then withTime data (withFlags z0.header true data[t + 3]!) (t + 4) else z0.header

/-- The member's fixed ten bytes: from `Header` to the fields FLG names, in two
passes; or an error other than truncation where the spec's checks fail. -/
theorem stage_head (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) {z0 : IS}
    {t : Nat} (hf : z0.format = .Gzip) (hpt : z0.part = .Header) (hn : z0.state.next = Int32.ofNat t)
    (he : z0.state.«end» = Int32.ofNat data.size) {m0 : Mem} (hm : Holds Pi data 0 data.size m0)
    (ht : t + 10 ≤ data.size) (hds : data.size < 2 ^ 31) {G : Nat} (hG : 2 ≤ G) {Q : Nat × (IS × RU) → Mem → Prop}
    (hok : MemberOk data t →
      Reaches F (loopN (parts input) (G - 2) (hz z0 (t + 10) (.Fields data[t + 3]!) (hdr1 data t z0), default))
        (· = m0) Q)
    (herr : ∀ e, e ≠ .TruncatedDeflateData → ¬ MemberOk data t →
      Q (1, (hz z0 (t + 4) .Header z0.header, .Err e)) m0) :
    Reaches F (loopN (parts input) G (z0, default)) (· = m0) Q := by
  obtain ⟨r, hy, hok1, hbad1⟩ := read_header_gzip (F := F) hpi hil z0 hf hn he (by omega) hds
  have hs4 : skip z0 4 = hz z0 (t + 4) z0.part z0.header := by
    rw [show (4 : Int32) = Int32.ofNat 4 from rfl]
    simp only [skip, hz, hn, i32_add]
  have hpass : ∀ s, nextPart default r = pure s →
      Reads F (parts input (z0, default)) (Holds Pi data 0 data.size) (· = s) := fun s hs => by
    rw [parts_header input z0 default hpt]
    exact Reads.bind (Reads.of_returns (P := (· = r)) hy rfl) fun _ e => e ▸ hs ▸ Reads.of_returns (Returns.pure _ _ _) rfl
  by_cases hmo : MemberOk data t
  · obtain rfl := hok1 hmo
    refine pass_reads (show 1 ≤ G by omega) hm (hpass _ rfl) fun _ e => ?_
    subst e
    have e1 : ({ { skip z0 4 with header := withFlags z0.header z0.keeps_header data[t + 3]! } with
        part := .Counted (0, 6, data[t + 3]!) } : IS) =
        hz z0 (t + 4) (.Counted (0, Int32.ofNat 6, data[t + 3]!)) (withFlags z0.header z0.keeps_header data[t + 3]!) := by
      rw [hs4]; rfl
    rw [e1]
    have hc : Reads F (parts input (hz z0 (t + 4) (.Counted (0, Int32.ofNat 6, data[t + 3]!))
        (withFlags z0.header z0.keeps_header data[t + 3]!), default)) (Holds Pi data 0 data.size)
        (· = .next ({ (kept (hz z0 (t + 4 + 6) (.Counted (0, Int32.ofNat 6, data[t + 3]!))
          (withFlags z0.header z0.keeps_header data[t + 3]!))
          (withTime data (withFlags z0.header z0.keeps_header data[t + 3]!) (t + 4))) with
            part := .Fields data[t + 3]! }, default)) := by
      rw [parts_counted z0 he (show t + 4 ≤ data.size by omega) (by decide) hds]
      simp only [show t + 4 + 6 ≤ data.size by omega, ↓reduceIte]
      exact Reads.bind (Reads.of_returns (P := (· = _)) (keep_time hpi hil _ (by omega) hds _) rfl)
        fun _ e => e ▸ Reads.of_returns (Returns.pure _ _ _) rfl
    refine pass_reads (show 1 ≤ G - 1 by omega) hm hc fun _ e => ?_
    subst e
    have e2 : ({ (kept (hz z0 (t + 4 + 6) (.Counted (0, Int32.ofNat 6, data[t + 3]!))
        (withFlags z0.header z0.keeps_header data[t + 3]!))
        (withTime data (withFlags z0.header z0.keeps_header data[t + 3]!) (t + 4))) with
          part := .Fields data[t + 3]! } : IS) = hz z0 (t + 10) (.Fields data[t + 3]!) (hdr1 data t z0) := by
      rw [kept_hz]
      unfold hdr1 withFlags
      cases z0.keeps_header <;> rfl
    dsimp only
    rw [e2, show G - 1 - 1 = G - 2 by omega]
    exact hok hmo
  · obtain ⟨e, rfl, hne⟩ := hbad1 hmo
    refine pass_reads (show 1 ≤ G by omega) hm (hpass _ rfl) fun _ e' => ?_
    subst e'
    dsimp only
    rw [hs4, hpt]
    exact herr e hne hmo

end

/-! ## The spec's optional fields -/

theorem extra_on (data : ByteArray) (p : Nat) (h : p + 2 ≤ data.size) :
    extraField data true p = .ok (some (data.extract (p + 2) (p + 2 + lev data p 2)), p + 2 + lev data p 2) := by
  simp [extraField, byteAt, show p < data.size by omega, show p + 1 < data.size by omega, bind, Except.bind, pure,
    Except.pure, lev_two]

theorem extra_short (data : ByteArray) (p : Nat) (h : data.size < p + 2) (x) : extraField data true p ≠ .ok x := by
  by_cases h0 : p < data.size
  · simp [extraField, byteAt, h0, show ¬ p + 1 < data.size by omega, bind, Except.bind]
  · simp [extraField, byteAt, h0, bind, Except.bind]

theorem skip_go_lt (data : ByteArray) : ∀ fuel i j, skipZeroTerminated.go data i fuel = .ok j → i < j := by
  intro fuel
  induction fuel with
  | zero => intro i j h; cases h
  | succ n ih =>
    intro i j h
    simp only [skipZeroTerminated.go, byteAt] at h
    split at h
    · simp only [bind, Except.bind] at h
      split at h
      · cases h; omega
      · have := ih _ _ h; omega
    · cases h

theorem zt_le (data : ByteArray) (on : Bool) (p : Nat) {v j} (h : zeroTerminated data on p = .ok (v, j)) : p ≤ j := by
  cases on
  · simp only [zeroTerminated, Bool.false_eq_true, ↓reduceIte, pure, Except.pure, Except.ok.injEq,
      Prod.mk.injEq] at h
    omega
  · simp only [zeroTerminated, ↓reduceIte, bind, Except.bind] at h
    rcases hs : skipZeroTerminated data p with _ | j' <;> simp only [hs] at h
    · cases h
    · simp only [pure, Except.pure, Except.ok.injEq, Prod.mk.injEq] at h
      have := skip_go_lt data _ _ _ hs
      omega

/-- FNAME or FCOMMENT from `p`, where the first zero byte from there is `k`. -/
theorem zt_on (data : ByteArray) {p k : Nat} (hpk : p ≤ k) (hk : k ≤ data.size)
    (hz : ∀ i, p ≤ i → i < k → data[i]!.toNat ≠ 0) (hend : k < data.size → data[k]!.toNat = 0) :
    (k < data.size → zeroTerminated data true p = .ok (some (data.extract p k), k + 1)) ∧
      (k = data.size → ∀ x, zeroTerminated data true p ≠ .ok x) := by
  obtain ⟨h1, h2⟩ := skip_eq data p k hpk hk hz hend
  refine ⟨fun hlt => ?_, fun heq x => ?_⟩
  · simp [zeroTerminated, h1 hlt, bind, Except.bind, pure, Except.pure]
  · obtain ⟨e, he⟩ := h2 heq
    simp [zeroTerminated, he, bind, Except.bind]

/-- The spec's fields from FNAME on, from `p`. -/
def fromName (data : ByteArray) (flg p : Nat) : Except Error (Option ByteArray × Option ByteArray × Nat) := do
  let name ← zeroTerminated data (flg &&& 0x08 != 0) p
  let comment ← zeroTerminated data (flg &&& 0x10 != 0) name.2
  return (name.1, comment.1, if flg &&& 0x02 != 0 then comment.2 + 2 else comment.2)

theorem gzipHeader_eq (data : ByteArray) (t : Nat) : gzipHeader data t = do
    let flg ← gzipFlags data t
    let extra ← extraField data (flg &&& 0x04 != 0) (t + 10)
    let r ← fromName data flg extra.2
    let h : GzipHeader :=
      { text := flg &&& 0x01 != 0, hcrc := flg &&& 0x02 != 0, mtime := le32At data (t + 4),
        os := (data.get! (t + 9)).toNat, extra := extra.1, name := r.1, comment := r.2.1 }
    return (h, r.2.2) := by
  simp only [gzipHeader, fromName, bind, Except.bind]
  rcases gzipFlags data t with _ | flg
  · rfl
  dsimp only
  rcases extraField data (flg &&& 4 != 0) (t + 10) with _ | ⟨e, i⟩
  · rfl
  dsimp only
  rcases zeroTerminated data (flg &&& 8 != 0) i with _ | ⟨n, j⟩
  · rfl
  dsimp only
  rcases zeroTerminated data (flg &&& 16 != 0) j with _ | ⟨c, k⟩ <;> rfl

theorem fromName_ge (data : ByteArray) (flg p : Nat) {r} (h : fromName data flg p = .ok r) : p ≤ r.2.2 := by
  simp only [fromName, bind, Except.bind] at h
  rcases h1 : zeroTerminated data (flg &&& 0x08 != 0) p with _ | ⟨n, j⟩ <;> rw [h1] at h
  · cases h
  dsimp only at h
  rcases h2 : zeroTerminated data (flg &&& 0x10 != 0) j with _ | ⟨c, k⟩ <;> rw [h2] at h
  · cases h
  simp only [pure, Except.pure, Except.ok.injEq] at h
  subst h
  have := zt_le data _ _ h1
  have := zt_le data _ _ h2
  dsimp only
  split <;> omega

/-- The header the spec reads, with these fields. -/
def hdrOf (data : ByteArray) (t flg : Nat) (v1 v2 v3 : Option ByteArray) : GzipHeader :=
  { text := flg &&& 0x01 != 0, hcrc := flg &&& 0x02 != 0, mtime := le32At data (t + 4),
    os := (data.get! (t + 9)).toNat, extra := v1, name := v2, comment := v3 }

/-- The header, where each of its stages succeeds. -/
theorem gzipHeader_run (data : ByteArray) (t : Nat) {flg p1 p2 p3 : Nat} {v1 v2 v3 : Option ByteArray}
    (hF : gzipFlags data t = .ok flg) (hE : extraField data (flg &&& 0x04 != 0) (t + 10) = .ok (v1, p1))
    (hN : zeroTerminated data (flg &&& 0x08 != 0) p1 = .ok (v2, p2))
    (hC : zeroTerminated data (flg &&& 0x10 != 0) p2 = .ok (v3, p3)) :
    gzipHeader data t = .ok (hdrOf data t flg v1 v2 v3, if flg &&& 0x02 != 0 then p3 + 2 else p3) := by
  simp only [gzipHeader, hF, hE, hN, hC, bind, Except.bind, pure, Except.pure]
  rfl

/-- The header ends past the input where a stage after FLG does. -/
theorem header_past (data : ByteArray) (t : Nat) {flg : Nat} (hF : gzipFlags data t = .ok flg)
    (hx : ∀ p1 v1, extraField data (flg &&& 0x04 != 0) (t + 10) = .ok (v1, p1) →
      ∀ r, fromName data flg p1 = .ok r → data.size < r.2.2) :
    ∀ h i, gzipHeader data t = .ok (h, i) → data.size < i := by
  intro h i hh
  rw [gzipHeader_eq, hF] at hh
  simp only [bind, Except.bind] at hh
  rcases hE : extraField data (flg &&& 0x04 != 0) (t + 10) with _ | ⟨v1, p1⟩ <;> rw [hE] at hh
  · cases hh
  dsimp only at hh
  rcases hN : fromName data flg p1 with _ | r <;> rw [hN] at hh
  · cases hh
  simp only [pure, Except.pure, Except.ok.injEq, Prod.mk.injEq] at hh
  rw [← hh.2]
  exact hx p1 v1 hE r hN

theorem fromName_past_name (data : ByteArray) {flg p : Nat}
    (hx : ∀ x, zeroTerminated data (flg &&& 0x08 != 0) p = .ok x → data.size < x.2) (r)
    (h : fromName data flg p = .ok r) : data.size < r.2.2 := by
  simp only [fromName, bind, Except.bind] at h
  rcases h1 : zeroTerminated data (flg &&& 0x08 != 0) p with _ | ⟨n, j⟩ <;> rw [h1] at h
  · cases h
  have hj := hx _ h1
  dsimp only at h hj
  rcases h2 : zeroTerminated data (flg &&& 0x10 != 0) j with _ | ⟨c, k⟩ <;> rw [h2] at h
  · cases h
  simp only [pure, Except.pure, Except.ok.injEq] at h
  subst h
  have := zt_le data _ _ h2
  dsimp only
  split <;> omega

theorem fromName_past_comment (data : ByteArray) {flg p p2 : Nat} {v2 : Option ByteArray}
    (hN : zeroTerminated data (flg &&& 0x08 != 0) p = .ok (v2, p2))
    (hx : ∀ x, zeroTerminated data (flg &&& 0x10 != 0) p2 = .ok x → data.size < x.2) (r)
    (h : fromName data flg p = .ok r) : data.size < r.2.2 := by
  simp only [fromName, bind, Except.bind, hN] at h
  rcases h2 : zeroTerminated data (flg &&& 0x10 != 0) p2 with _ | ⟨c, k⟩ <;> rw [h2] at h
  · cases h
  have hk := hx _ h2
  simp only [pure, Except.pure, Except.ok.injEq] at h
  subst h
  dsimp only at hk ⊢
  split <;> omega

theorem fromName_past_crc (data : ByteArray) {flg p p2 p3 : Nat} {v2 v3 : Option ByteArray}
    (hN : zeroTerminated data (flg &&& 0x08 != 0) p = .ok (v2, p2))
    (hC : zeroTerminated data (flg &&& 0x10 != 0) p2 = .ok (v3, p3))
    (hx : data.size < if flg &&& 0x02 != 0 then p3 + 2 else p3) (r)
    (h : fromName data flg p = .ok r) : data.size < r.2.2 := by
  simp only [fromName, bind, Except.bind, hN, hC, pure, Except.pure, Except.ok.injEq] at h
  subst h
  exact hx

/-! ## The optional fields' stages -/

theorem holds_self (d : ByteArray) : HoldsBytes d.data (Int32.ofNat d.size) d := by
  refine ⟨rfl, Nat.le_refl _, fun k hk => ?_⟩
  rw [getElem!_pos d k hk, getElem!_pos d.data k hk]
  rfl

/-- The header with the extra field `v` the spec read, where it keeps one. -/
def withExtra (K : Bool) (w : «core:deflate/GzipHeader») : Option ByteArray → «core:deflate/GzipHeader»
  | some d => if K then { w with extra := { repr := d.data, used := Int32.ofNat d.size } } else w
  | none => w

theorem clr4 : ∀ fl : UInt8, fl.toNat &&& 4 = 0 → fl &&& ~~~4 = fl := by decide

section
variable {input : Input} {data : ByteArray} {Pi F : Nat}

/-- FEXTRA, where FLG names it: XLEN, then the bytes it counts. -/
theorem stage_extra (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) {z0 : IS}
    (he : z0.state.«end» = Int32.ofNat data.size) {m0 : Mem} (hm : Holds Pi data 0 data.size m0)
    (hds : data.size < 2 ^ 30) (hF : data.size < F) {G : Nat} (hG : 2 ≤ G) {Q : Nat × (IS × RU) → Mem → Prop}
    {p : Nat} (hp : p ≤ data.size) (fl : UInt8) (w : «core:deflate/GzipHeader»)
    (hok : ∀ v p', extraField data (fl.toNat &&& 4 != 0) p = .ok (v, p') → p' ≤ data.size → ∀ G', G ≤ G' + 2 →
      Reaches F (loopN (parts input) G' (hz z0 p' (.Fields (fl &&& ~~~4)) (withExtra z0.keeps_header w v), default))
        (· = m0) Q)
    (herr : ∀ e q pt w', pt ≠ .Header → pt ≠ .End →
      (∀ x, extraField data (fl.toNat &&& 4 != 0) p = .ok x → data.size < x.2) →
      Q (1, (hz z0 q pt w', .Err e)) m0) :
    Reaches F (loopN (parts input) G (hz z0 p (.Fields fl) w, default)) (· = m0) Q := by
  by_cases h4 : fl.toNat &&& 4 = 0
  · have := hok none p (by simp [extraField, h4, pure, Except.pure]) hp G (by omega)
    rwa [clr4 fl h4] at this
  have hon : (fl.toNat &&& 4 != 0) = true := by simpa using h4
  rw [hon] at hok herr
  by_cases hp2 : p + 2 ≤ data.size
  · have hy := open_extra (F := F) hpi hil (hz z0 p (.Fields fl) w) rfl he hp2 (by omega) h4
    have h1 : Reads F (parts input (hz z0 p (.Fields fl) w, default)) (Holds Pi data 0 data.size)
        (· = .next (hz z0 (p + 2) (.Counted (4, Int32.ofNat (lev data p 2), fl &&& ~~~4)) w, default)) := by
      rw [parts_fields input _ default fl rfl]
      refine Reads.bind (Reads.of_returns (P := (· = _)) hy rfl) fun _ e => e ▸ Reads.of_returns (Returns.pure _ _ _) ?_
      simp only [show (2 : Int32) = Int32.ofNat 2 from rfl, skip_hz]
      rfl
    refine pass_reads (by omega) hm h1 fun _ e => ?_
    subst e
    have hv : lev data p 2 < 2 ^ 16 := by
      rw [lev_two]; have := data[p]!.toNat_lt; have := data[p + 1]!.toNat_lt; omega
    have hspec := extra_on data p hp2
    by_cases hin : p + 2 + lev data p 2 ≤ data.size
    · have hs : (data.extract (p + 2) (p + 2 + lev data p 2)).size = lev data p 2 := by simp; omega
      have h2 : Reads F (parts input (hz z0 (p + 2) (.Counted (4, Int32.ofNat (lev data p 2), fl &&& ~~~4)) w,
          default)) (Holds Pi data 0 data.size)
          (· = .next (hz z0 (p + 2 + lev data p 2) (.Fields (fl &&& ~~~4))
            (withExtra z0.keeps_header w (some (data.extract (p + 2) (p + 2 + lev data p 2)))), default)) := by
        rw [parts_counted z0 he hp2 (by omega) (by omega)]
        simp only [hin, ↓reduceIte]
        refine Reads.bind (Reads.of_returns (P := (· = _))
          (keep_extra hpi hil _ hin (by omega) hF) rfl) fun _ e => e ▸ Reads.of_returns (Returns.pure _ _ _) ?_
        simp only [kept_hz, withExtra, hs]
        cases z0.keeps_header <;> rfl
      refine pass_reads (by omega) hm h2 fun _ e => ?_
      subst e
      exact hok _ _ hspec hin _ (by omega)
    · have h2 : Reads F (parts input (hz z0 (p + 2) (.Counted (4, Int32.ofNat (lev data p 2), fl &&& ~~~4)) w,
          default)) (Holds Pi data 0 data.size)
          (· = .done 1 (hz z0 data.size (.Counted (4, Int32.ofNat (lev data p 2) - Int32.ofNat (data.size - (p + 2)),
            fl &&& ~~~4)) w, .Err .TruncatedDeflateData)) := by
        rw [parts_counted z0 he hp2 (by omega) (by omega)]
        simp only [hin, ↓reduceIte]
        exact Reads.of_returns (Returns.pure _ _ _) rfl
      refine pass_reads (by omega) hm h2 fun _ e => ?_
      subst e
      refine herr _ _ _ _ (fun h => nomatch h) (fun h => nomatch h) fun x hx => ?_
      rw [hspec] at hx
      cases hx
      dsimp only
      omega
  · have h1 : Reads F (parts input (hz z0 p (.Fields fl) w, default)) (Holds Pi data 0 data.size)
        (· = .done 1 (hz z0 p (.Fields fl) w, .Err .TruncatedDeflateData)) := by
      rw [parts_fields input _ default fl rfl,
        open_extra_short (hz z0 p (.Fields fl) w) rfl he hp (by omega) (by omega) h4]
      exact Reads.of_returns (Returns.pure _ _ _) rfl
    refine pass_reads (by omega) hm h1 fun _ e => ?_
    subst e
    exact herr _ _ _ _ (fun h => nomatch h) (fun h => nomatch h) fun x hx => absurd hx (extra_short data p (by omega) x)

end

/-- `s` holds the text `n` the spec read, where `n` is valid UTF-8. -/
def TextAgrees (s : Str) : Option ByteArray → Prop
  | none => s.used = 0
  | some n => Utf8.ValidAll n → HoldsBytes s.repr s.used n

/-- The header with the text `v` the spec read, set by `upd`, where it keeps one. -/
def TextStep (K : Bool) (w : «core:deflate/GzipHeader») (upd : «core:deflate/GzipHeader» → Str → «core:deflate/GzipHeader») :
    Option ByteArray → «core:deflate/GzipHeader» → Prop
  | none, w' => w' = w
  | some n, w' => if K then ∃ s, w' = upd w s ∧ TextAgrees s (some n) else w' = w

abbrev GH := «core:deflate/GzipHeader»

theorem TextStep.keep {K : Bool} {w : GH} {upd : GH → Str → GH} {v : Option ByteArray} {w' : GH}
    (h : TextStep K w upd v w') {β : Type} (π : GH → β) (hπ : ∀ w s, π (upd w s) = π w) : π w' = π w := by
  cases v with
  | none => simp only [TextStep] at h; rw [h]
  | some n =>
    simp only [TextStep] at h
    split at h
    · obtain ⟨s, rfl, -⟩ := h; exact hπ _ _
    · rw [h]

theorem TextStep.agrees {w : GH} {upd : GH → Str → GH} {v : Option ByteArray} {w' : GH}
    (h : TextStep true w upd v w') (π : GH → Str) (hπ : ∀ w s, π (upd w s) = s) (h0 : (π w).used = 0) :
    TextAgrees (π w') v := by
  cases v with
  | none => simp only [TextStep] at h; rw [h]; exact h0
  | some n =>
    simp only [TextStep, ↓reduceIte] at h
    obtain ⟨s, rfl, hs⟩ := h
    rw [hπ]; exact hs

/-- `w` holds what the spec read of the header `h`. -/
def HeaderAgrees (w : GH) (h : GzipHeader) : Prop :=
  w.text = h.text ∧ w.hcrc = h.hcrc ∧ w.time = h.mtime ∧ w.os = Int32.ofNat h.os ∧
    HoldsBytes w.extra.repr w.extra.used (h.extra.getD .empty) ∧ TextAgrees w.name h.name ∧
    TextAgrees w.comment h.comment

/-- The header a stream holds once it has read `h`: `h` where it keeps one,
else the header it started with. -/
def HdrW (K : Bool) (w0 w : GH) (h : GzipHeader) : Prop := (K = true → HeaderAgrees w h) ∧ (K = false → w = w0)

def nameUpd (w : GH) (s : Str) : GH := { w with name := s }
def commentUpd (w : GH) (s : Str) : GH := { w with comment := s }

theorem u8_bit (x c : UInt8) : (x &&& c != 0) = (x.toNat &&& c.toNat != 0) := by
  rw [u8_and_ne]
  by_cases h : x.toNat &&& c.toNat = 0 <;> simp [h]

/-- The header a stream ends with agrees with the spec's, field by field. -/
theorem hdr_agrees (data : ByteArray) (t : Nat) (z0 : IS)
    (hw0 : z0.keeps_header = true → z0.header.extra.used = 0 ∧ z0.header.name.used = 0 ∧ z0.header.comment.used = 0)
    {v1 v2 v3 : Option ByteArray} {w2 w3 : GH}
    (hT2 : TextStep z0.keeps_header (withExtra z0.keeps_header (hdr1 data t z0) v1) nameUpd v2 w2)
    (hT3 : TextStep z0.keeps_header w2 commentUpd v3 w3) :
    HdrW z0.keeps_header z0.header w3 (hdrOf data t data[t + 3]!.toNat v1 v2 v3) := by
  cases hK : z0.keeps_header
  · rw [hK] at hT2 hT3
    refine ⟨fun h => (nomatch h), fun _ => ?_⟩
    have e1 : withExtra false (hdr1 data t z0) v1 = z0.header := by
      cases v1 <;> simp [withExtra, hdr1, hK]
    have e2 : w2 = z0.header := by rw [← e1]; cases v2 <;> simpa [TextStep] using hT2
    rw [e2] at hT3
    cases v3 <;> simpa [TextStep] using hT3
  · rw [hK] at hT2 hT3
    obtain ⟨hx0, hn0, hc0⟩ := hw0 hK
    refine ⟨fun _ => ?_, fun h => (nomatch h)⟩
    have k3 : ∀ {β} (π : GH → β), (∀ w s, π (commentUpd w s) = π w) → (∀ w s, π (nameUpd w s) = π w) →
        π w3 = π (withExtra true (hdr1 data t z0) v1) := fun π h3 h2 =>
      (hT3.keep π h3).trans (hT2.keep π h2)
    have hw1 : ∀ {β} (π : GH → β), (∀ w l, π { w with extra := l } = π w) →
        π (withExtra true (hdr1 data t z0) v1) = π (hdr1 data t z0) := fun π h => by
      cases v1 <;> simp [withExtra, h]
    have hh : hdr1 data t z0 = withTime data (withFlags z0.header true data[t + 3]!) (t + 4) := by
      simp [hdr1, hK]
    refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
    · rw [k3 (·.text) (fun _ _ => rfl) (fun _ _ => rfl), hw1 (·.text) (fun _ _ => rfl), hh]
      exact u8_bit _ 1
    · rw [k3 (·.hcrc) (fun _ _ => rfl) (fun _ _ => rfl), hw1 (·.hcrc) (fun _ _ => rfl), hh]
      exact u8_bit _ 2
    · rw [k3 (·.time) (fun _ _ => rfl) (fun _ _ => rfl), hw1 (·.time) (fun _ _ => rfl), hh]
      simp only [withTime, hdrOf, le32At, lev_four, get!_eq, Nat.toUInt32]
    · rw [k3 (·.os) (fun _ _ => rfl) (fun _ _ => rfl), hw1 (·.os) (fun _ _ => rfl), hh]
      simp only [withTime, hdrOf, get!_eq, show t + 4 + 5 = t + 9 by omega]
    · rw [k3 (·.extra) (fun _ _ => rfl) (fun _ _ => rfl)]
      cases v1 with
      | none =>
        simp only [withExtra, hh, withTime, withFlags, ↓reduceIte, hdrOf, Option.getD_none]
        exact ⟨hx0, Nat.zero_le _, fun _ h => absurd h (Nat.not_lt_zero _)⟩
      | some d => simpa [withExtra, hdrOf] using holds_self d
    · rw [hT3.keep (·.name) (fun _ _ => rfl)]
      refine hT2.agrees (·.name) (fun _ _ => rfl) ?_
      rw [hw1 (·.name) (fun _ _ => rfl), hh]
      exact hn0
    · refine hT3.agrees (·.comment) (fun _ _ => rfl) ?_
      rw [hT2.keep (·.comment) (fun _ _ => rfl), hw1 (·.comment) (fun _ _ => rfl), hh]
      exact hc0

section
variable {input : Input} {data : ByteArray} {Pi F : Nat}

/-- FNAME or FCOMMENT, where FLG names it: the bytes up to a zero byte. -/
theorem stage_text (hpi : input.block.ptr = Int32.ofNat Pi) {z0 : IS}
    (he : z0.state.«end» = Int32.ofNat data.size) {m0 : Mem} (hm : Holds Pi data 0 data.size m0)
    (hds : 4 * data.size + 8 < 2 ^ 30) (hF : data.size + 4 < F) {G : Nat} (hG : 2 ≤ G)
    {Q : Nat × (IS × RU) → Mem → Prop} {p : Nat} (hp : p ≤ data.size) (fl f : UInt8) (w : «core:deflate/GzipHeader»)
    (upd : «core:deflate/GzipHeader» → Str → «core:deflate/GzipHeader»)
    (hopen : fl.toNat &&& f.toNat ≠ 0 → ∀ z, «core:deflate/core:deflate/InflateStream::open_field» z input fl =
      pure (.Ok (.Terminated (f, fl &&& ~~~f)), z))
    (hclr : fl.toNat &&& f.toNat = 0 → fl &&& ~~~f = fl)
    (hkeep : ∀ (z : IS) a len, a + len ≤ data.size →
      Reads F («core:deflate/core:deflate/InflateStream::keep_field» z input f (Int32.ofNat a) (Int32.ofNat len))
        (Holds Pi data 0 data.size) fun r => TextKept data z a len (fun s => { z with header := upd z.header s }) r.2)
    (hok : ∀ v p' w', zeroTerminated data (fl.toNat &&& f.toNat != 0) p = .ok (v, p') → p' ≤ data.size →
      TextStep z0.keeps_header w upd v w' → ∀ G', G ≤ G' + 2 →
      Reaches F (loopN (parts input) G' (hz z0 p' (.Fields (fl &&& ~~~f)) w', default)) (· = m0) Q)
    (herr : ∀ e q pt w', pt ≠ .Header → pt ≠ .End →
      (∀ x, zeroTerminated data (fl.toNat &&& f.toNat != 0) p = .ok x → data.size < x.2) →
      Q (1, (hz z0 q pt w', .Err e)) m0) :
    Reaches F (loopN (parts input) G (hz z0 p (.Fields fl) w, default)) (· = m0) Q := by
  by_cases hf : fl.toNat &&& f.toNat = 0
  · have := hok none p w (by simp [zeroTerminated, hf, pure, Except.pure]) hp rfl G (by omega)
    rwa [hclr hf] at this
  have hon : (fl.toNat &&& f.toNat != 0) = true := by simpa using hf
  rw [hon] at hok herr
  have h1 : Reads F (parts input (hz z0 p (.Fields fl) w, default)) (Holds Pi data 0 data.size)
      (· = .next (hz z0 p (.Terminated (f, fl &&& ~~~f)) w, default)) := by
    rw [parts_fields input _ default fl rfl, hopen hf]
    exact Reads.of_returns (Returns.pure _ _ _) rfl
  refine pass_reads (by omega) hm h1 fun _ e => ?_
  subst e
  obtain ⟨k, hpk, hk, hnz, hend⟩ := zero_scan data (data.size - p) p rfl hp
  obtain ⟨hzok, hzend⟩ := zt_on data hpk hk hnz hend
  have h2 := parts_terminated (F := F) hpi z0 he hpk hk hnz hend (by omega) (by omega) f (fl &&& ~~~f) w default
    (fun _ => hkeep _ p (k - p) (by omega))
  refine pass_reads (by omega) hm h2 fun r hr => ?_
  rcases hr with ⟨rfl, rfl⟩ | ⟨hks, x, hx, rfl⟩
  · exact herr _ _ _ _ (fun h => nomatch h) (fun h => nomatch h) fun y hy => absurd hy (hzend rfl y)
  · dsimp only
    have hkp : p + (k - p) = k := by omega
    unfold TextKept at hx
    rw [hkp] at hx
    split at hx
    · rename_i hK'
      have hK : z0.keeps_header = true := hK'
      obtain ⟨s, hs, hv⟩ := hx
      rw [hs]
      refine hok (some (data.extract p k)) (k + 1) (upd w s) (hzok hks) (by omega) ?_ (G - 1 - 1) (by omega)
      simp only [TextStep, hK, ↓reduceIte]
      refine ⟨s, rfl, fun hval => ?_⟩
      rw [hv hval, textOf, hkp]
      have := holds_self (data.extract p k)
      rwa [show (data.extract p k).size = k - p by simp; omega] at this
    · rename_i hK'
      have hK : z0.keeps_header = false := by simpa [hz] using hK'
      rw [hx]
      refine hok (some (data.extract p k)) (k + 1) w (hzok hks) (by omega) ?_ (G - 1 - 1) (by omega)
      simp only [TextStep, hK, Bool.false_eq_true, ↓reduceIte]

/-- FHCRC, where FLG names it: two bytes, skipped. Then the blocks. -/
theorem stage_crc {z0 : IS} (he : z0.state.«end» = Int32.ofNat data.size) {m0 : Mem}
    (hm : Holds Pi data 0 data.size m0) (hds : data.size < 2 ^ 30) {G : Nat} (hG : 3 ≤ G)
    {Q : Nat × (IS × RU) → Mem → Prop} {p : Nat} (hp : p ≤ data.size) (fl : UInt8) (w : «core:deflate/GzipHeader»)
    (h4 : fl.toNat &&& 4 = 0) (h8 : fl.toNat &&& 8 = 0) (h16 : fl.toNat &&& 16 = 0)
    (hok : ∀ G', G ≤ G' + 3 → (if fl.toNat &&& 2 != 0 then p + 2 else p) ≤ data.size →
      Reaches F (loopN (parts input) G' (hz z0 (if fl.toNat &&& 2 != 0 then p + 2 else p) .Body w, default))
        (· = m0) Q)
    (herr : ∀ e q pt w', pt ≠ .Header → pt ≠ .End → data.size < (if fl.toNat &&& 2 != 0 then p + 2 else p) →
      Q (1, (hz z0 q pt w', .Err e)) m0) :
    Reaches F (loopN (parts input) G (hz z0 p (.Fields fl) w, default)) (· = m0) Q := by
  have hbody : ∀ q fl', fl'.toNat &&& 4 = 0 → fl'.toNat &&& 8 = 0 → fl'.toNat &&& 16 = 0 → fl'.toNat &&& 2 = 0 →
      Reads F (parts input (hz z0 q (.Fields fl') w, default)) (Holds Pi data 0 data.size)
        (· = .next (hz z0 q .Body w, default)) := fun q fl' a b c d => by
    rw [parts_fields input _ default fl' rfl, open_body _ a b c d]
    exact Reads.of_returns (Returns.pure _ _ _) rfl
  by_cases h2 : fl.toNat &&& 2 = 0
  · have hc : (fl.toNat &&& 2 != 0) = false := by simpa using h2
    simp only [hc, Bool.false_eq_true, ↓reduceIte] at hok
    exact pass_reads (by omega) hm (hbody p fl h4 h8 h16 h2) fun _ e => e ▸ hok _ (by omega) hp
  have hc : (fl.toNat &&& 2 != 0) = true := by simpa using h2
  simp only [hc, ↓reduceIte] at hok herr
  have h1 : Reads F (parts input (hz z0 p (.Fields fl) w, default)) (Holds Pi data 0 data.size)
      (· = .next (hz z0 p (.Counted (2, 2, fl &&& ~~~2)) w, default)) := by
    rw [parts_fields input _ default fl rfl, open_crc _ h4 h8 h16 h2]
    exact Reads.of_returns (Returns.pure _ _ _) rfl
  refine pass_reads (by omega) hm h1 fun _ e => ?_
  subst e
  rw [show (2 : Int32) = Int32.ofNat 2 from rfl,
    show ((2 : UInt8), Int32.ofNat 2, fl &&& ~~~2) = (2, Int32.ofNat 2, fl &&& ~~~2) from rfl]
  by_cases hin : p + 2 ≤ data.size
  · have h2' : Reads F (parts input (hz z0 p (.Counted (2, Int32.ofNat 2, fl &&& ~~~2)) w, default))
        (Holds Pi data 0 data.size) (· = .next (hz z0 (p + 2) (.Fields (fl &&& ~~~2)) w, default)) := by
      rw [parts_counted z0 he hp (by decide) (by omega)]
      simp only [hin, ↓reduceIte, keep_crc, pure_bind]
      exact Reads.of_returns (Returns.pure _ _ _) rfl
    refine pass_reads (by omega) hm h2' fun _ e => ?_
    subst e
    have hb := hbody (p + 2) (fl &&& ~~~2) (by revert h4; generalize fl = x; revert x; decide)
      (by revert h8; generalize fl = x; revert x; decide) (by revert h16; generalize fl = x; revert x; decide)
      (by generalize fl = x; revert x; decide)
    exact pass_reads (by omega) hm hb fun _ e => e ▸ hok _ (by omega) hin
  · have h2' : Reads F (parts input (hz z0 p (.Counted (2, Int32.ofNat 2, fl &&& ~~~2)) w, default))
        (Holds Pi data 0 data.size)
        (· = .done 1 (hz z0 data.size (.Counted (2, Int32.ofNat 2 - Int32.ofNat (data.size - p), fl &&& ~~~2)) w,
          .Err .TruncatedDeflateData)) := by
      rw [parts_counted z0 he hp (by decide) (by omega)]
      simp only [hin, ↓reduceIte]
      exact Reads.of_returns (Returns.pure _ _ _) rfl
    exact pass_reads (by omega) hm h2' fun _ e =>
      e ▸ herr _ _ _ _ (fun h => nomatch h) (fun h => nomatch h) (by omega)

end

theorem clr_and (x a b c : UInt8) (h : ~~~a &&& b = c) :
    (x &&& ~~~a).toNat &&& b.toNat = x.toNat &&& c.toNat := by
  rw [← UInt8.toNat_and, ← UInt8.toNat_and, UInt8.and_assoc, h]

theorem clr8 : ∀ fl : UInt8, fl.toNat &&& 8 = 0 → fl &&& ~~~8 = fl := by decide
theorem clr16 : ∀ fl : UInt8, fl.toNat &&& 16 = 0 → fl &&& ~~~16 = fl := by decide

section
variable {input : Input} {data : ByteArray} {Pi F : Nat}

/-- A gzip member's header, from `Header` to `Body`: where the spec reads it
and it ends within the input, the stream reaches the blocks there with the
spec's header; else it fails, and so does the spec. -/
theorem stage_header (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) {z0 : IS}
    {t : Nat} (hf : z0.format = .Gzip) (hpt : z0.part = .Header) (hn : z0.state.next = Int32.ofNat t)
    (he : z0.state.«end» = Int32.ofNat data.size) {m0 : Mem} (hm : Holds Pi data 0 data.size m0)
    (hw0 : z0.keeps_header = true → z0.header.extra.used = 0 ∧ z0.header.name.used = 0 ∧ z0.header.comment.used = 0)
    (ht : t + 10 ≤ data.size) (hds : 4 * data.size + 8 < 2 ^ 30) (hF : data.size + 4 < F) {G : Nat} (hG : 13 ≤ G)
    {Q : Nat × (IS × RU) → Mem → Prop}
    (hok : ∀ h i w G', gzipHeader data t = .ok (h, i) → i ≤ data.size → HdrW z0.keeps_header z0.header w h →
      G ≤ G' + 11 → Reaches F (loopN (parts input) G' (hz z0 i .Body w, default)) (· = m0) Q)
    (herr : ∀ e q pt w', (e = .TruncatedDeflateData → pt ≠ .Header ∧ pt ≠ .End) →
      (∀ h i, gzipHeader data t = .ok (h, i) → data.size < i) → Q (1, (hz z0 q pt w', .Err e)) m0) :
    Reaches F (loopN (parts input) G (z0, default)) (· = m0) Q := by
  have nH : ∀ {pt : Part}, pt ≠ .Header → pt ≠ .End → ∀ e : «core:deflate/DeflateError»,
      e = .TruncatedDeflateData → pt ≠ .Header ∧ pt ≠ .End := fun a b _ _ => ⟨a, b⟩
  refine stage_head hpi hil hf hpt hn he hm ht (by omega) (by omega) (fun hmo => ?_) fun e hne hmo =>
    herr e _ _ _ (fun h => absurd h hne) fun h i hh => by
      rw [gzipHeader_eq] at hh
      simp only [bind, Except.bind] at hh
      rcases hg : gzipFlags data t with _ | f <;> rw [hg] at hh
      · cases hh
      · exact absurd hg (gzipFlags_bad data t (by omega) hmo f)
  have hF0 := gzipFlags_ok data t (by omega) hmo
  have hagr := fun {v1 v2 v3 w2 w3} => @hdr_agrees data t z0 hw0 v1 v2 v3 w2 w3
  generalize data[t + 3]! = fl0 at hF0 hagr ⊢
  -- The flags `open_field` has yet to clear, against FLG.
  have b14 : (fl0 &&& ~~~4).toNat &&& 4 = 0 := (clr_and fl0 4 4 0 (by decide)).trans (Nat.and_zero _)
  have b28 : (fl0 &&& ~~~4 &&& ~~~8).toNat &&& 8 = 0 := (clr_and _ 8 8 0 (by decide)).trans (Nat.and_zero _)
  have b24 : (fl0 &&& ~~~4 &&& ~~~8).toNat &&& 4 = 0 := (clr_and _ 8 4 4 (by decide)).trans b14
  have b316 : (fl0 &&& ~~~4 &&& ~~~8 &&& ~~~16).toNat &&& 16 = 0 :=
    (clr_and _ 16 16 0 (by decide)).trans (Nat.and_zero _)
  have b38 : (fl0 &&& ~~~4 &&& ~~~8 &&& ~~~16).toNat &&& 8 = 0 := (clr_and _ 16 8 8 (by decide)).trans b28
  have b34 : (fl0 &&& ~~~4 &&& ~~~8 &&& ~~~16).toNat &&& 4 = 0 := (clr_and _ 16 4 4 (by decide)).trans b24
  have e8 : ((fl0 &&& ~~~4).toNat &&& (8 : UInt8).toNat != 0) = (fl0.toNat &&& 0x08 != 0) := by
    rw [clr_and fl0 4 8 8 (by decide)]; rfl
  have e16 : ((fl0 &&& ~~~4 &&& ~~~8).toNat &&& (16 : UInt8).toNat != 0) = (fl0.toNat &&& 0x10 != 0) := by
    rw [clr_and _ 8 16 16 (by decide), clr_and fl0 4 16 16 (by decide)]; rfl
  have e2 : ((fl0 &&& ~~~4 &&& ~~~8 &&& ~~~16).toNat &&& 2 != 0) = (fl0.toNat &&& 0x02 != 0) := by
    rw [show (fl0 &&& ~~~4 &&& ~~~8 &&& ~~~16).toNat &&& 2 = fl0.toNat &&& 2 from
      ((clr_and _ 16 2 2 (by decide)).trans (clr_and _ 8 2 2 (by decide))).trans (clr_and fl0 4 2 2 (by decide))]
  refine stage_extra hpi hil he hm (by omega) (by omega) (show 2 ≤ G - 2 by omega) (by omega) fl0 _
    (fun v1 p1 hE hp1 G1 hG1 => ?_)
    fun e q pt w' a b hx => herr e q pt w' (nH a b e) (header_past data t hF0 fun p1 v1 hE r hr => by
      have := hx _ hE; have := fromName_ge data _ _ hr; dsimp only at *; omega)
  refine stage_text hpi he hm hds hF (show 2 ≤ G1 by omega) hp1 (fl0 &&& ~~~4) 8 _ nameUpd
    (fun h z => open_name z b14 h) (clr8 _) (fun z a len hal => keep_name hpi hil z hal hds hF)
    (fun v2 p2 w2 hN hp2 hT2 G2 hG2 => ?_)
    fun e q pt w' a b hx => herr e q pt w' (nH a b e) (header_past data t hF0 fun p1' v1' hE' r hr => by
      rw [hE] at hE'; cases hE'; rw [e8] at hx; exact fromName_past_name data hx r hr)
  rw [e8] at hN
  refine stage_text hpi he hm hds hF (show 2 ≤ G2 by omega) hp2 (fl0 &&& ~~~4 &&& ~~~8) 16 _ commentUpd
    (fun h z => open_comment z b24 b28 h) (clr16 _) (fun z a len hal => keep_comment hpi hil z hal hds hF)
    (fun v3 p3 w3 hC hp3 hT3 G3 hG3 => ?_)
    fun e q pt w' a b hx => herr e q pt w' (nH a b e) (header_past data t hF0 fun p1' v1' hE' r hr => by
      rw [hE] at hE'; cases hE'; rw [e16] at hx; exact fromName_past_comment data hN hx r hr)
  rw [e16] at hC
  refine stage_crc he hm (by omega) (show 3 ≤ G3 by omega) hp3 _ w3 b34 b38 b316 (fun G4 hG4 hpe => ?_)
    fun e q pt w' a b hlt => herr e q pt w' (nH a b e) (header_past data t hF0 fun p1' v1' hE' r hr => by
      rw [hE] at hE'; cases hE'; rw [e2] at hlt; exact fromName_past_crc data hN hC hlt r hr)
  rw [e2] at hpe ⊢
  exact hok _ _ w3 G4 (gzipHeader_run data t hF0 hE hN hC) hpe (hagr hT2 hT3) (by omega)

end

/-! ## The trailer -/

theorem lev_eight (data : ByteArray) (t : Nat) : lev data t 8 = lev data t 4 + lev data (t + 4) 4 * 2 ^ 32 := by
  rw [lev_four, lev_four]
  simp only [lev, digits_succ, show digits 8 (fun k => data[t + k]!.toNat) 0 = 0 from rfl, Nat.add_assoc,
    Nat.reduceAdd, Nat.reduceMul, Nat.reducePow, Nat.zero_add, Nat.add_zero]
  omega

theorem cast_u64_u32 (n : Nat) : (Wado.cast (UInt64.ofNat n) : UInt32) = UInt32.ofNat n := by
  simp only [Wado.cast, WInt.toInt, WInt.ofInt, UInt32.ofInt, UInt64.toNat_ofNat']
  apply UInt32.toNat_inj.mp
  simp
  omega

theorem u64_shr32 (n : Nat) (hn : n < 2 ^ 64) : UInt64.ofNat n >>> (32 : UInt64) = UInt64.ofNat (n / 2 ^ 32) := by
  apply UInt64.toNat_inj.mp
  simp [UInt64.toNat_shiftRight, Nat.shiftRight_eq_div_pow, Nat.mod_eq_of_lt hn]
  omega

theorem u32_ofNat_low (a b : Nat) : UInt32.ofNat (a + b * 2 ^ 32) = UInt32.ofNat a := by
  apply UInt32.toNat_inj.mp
  simp

section
variable {input : Input} {data : ByteArray} {Pi F : Nat}

/-- `check_trailer` on a gzip member: CRC-32, then ISIZE. -/
theorem check_trailer_gzip (hpi : input.block.ptr = Int32.ofNat Pi) (hil : input.len = Int32.ofNat data.size) (z : IS)
    {q : Nat} (hf : z.format = .Gzip) (hn : z.state.next = Int32.ofNat q) (he : z.state.«end» = Int32.ofNat data.size)
    (hq : q ≤ data.size) (hds : data.size < 2 ^ 31) :
    ∃ r, Returns F («core:deflate/core:deflate/InflateStream::check_trailer» z input) r (Holds Pi data 0 data.size) ∧
      (q + 8 ≤ data.size →
        r = (if z.checksum != UInt32.ofNat (lev data q 4) then .Err .Crc32Mismatch
          else if z.total != UInt32.ofNat (lev data (q + 4) 4) then .Err .IsizeMismatch else .Ok, skip z 8)) ∧
      (data.size < q + 8 → r = (.Err .TruncatedDeflateData, z)) := by
  have hfz : (z.format == .Zlib) = false := by rw [hf]; rfl
  by_cases h8 : q + 8 ≤ data.size
  · refine ⟨_, fun mem hm => ?_, fun _ => rfl, fun h => absurd h8 (by omega)⟩
    have hl : lev data (q + 4) 4 < 2 ^ 32 := by
      rw [lev_four]
      have := data[q + 4]!.toNat_lt; have := data[q + 4 + 1]!.toNat_lt; have := data[q + 4 + 2]!.toNat_lt
      have := data[q + 4 + 3]!.toNat_lt; omega
    have hl4 : lev data q 4 < 2 ^ 32 := by
      rw [lev_four]
      have := data[q]!.toNat_lt; have := data[q + 1]!.toNat_lt; have := data[q + 2]!.toNat_lt
      have := data[q + 3]!.toNat_lt; omega
    have h64 : lev data q 8 < 2 ^ 64 := by rw [lev_eight]; omega
    simp only [«core:deflate/core:deflate/InflateStream::check_trailer», hfz, Bool.false_eq_true, ↓reduceIte]
    rw [TranslatedAllocator.bind_ok _ _ _ _ _ _ (take_u64 hpi hil z hn he h8 hds mem hm)]
    dsimp only
    rw [cast_u64_u32, u64_shr32 _ h64, cast_u64_u32, lev_eight, u32_ofNat_low,
      show (lev data q 4 + lev data (q + 4) 4 * 2 ^ 32) / 2 ^ 32 = lev data (q + 4) 4 by omega]
    simp only [skip]
    by_cases hc : (z.checksum != UInt32.ofNat (lev data q 4)) = true
    · simp only [hc, ↓reduceIte]; rfl
    · simp only [hc, Bool.false_eq_true, ↓reduceIte]
      by_cases hs : ((skip z 8).total != UInt32.ofNat (lev data (q + 4) 4)) = true
      · simp only [skip] at hs; simp only [hs, ↓reduceIte]; rfl
      · simp only [skip] at hs; simp only [hs, Bool.false_eq_true, ↓reduceIte]; rfl
  · refine ⟨_, fun mem _ => ?_, fun h => absurd h h8, fun _ => rfl⟩
    simp only [«core:deflate/core:deflate/InflateStream::check_trailer», hfz, Bool.false_eq_true, ↓reduceIte,
      take_u64_short z hn he hq (by omega) hds, pure_bind]
    rfl

end

/-! ## The spec's gzip member at `t` -/

theorem u32le_ok (data : ByteArray) (t : Nat) (h : t + 4 ≤ data.size) :
    u32le data t = .ok (UInt32.ofNat (lev data t 4)) := by
  simp only [u32le, byteAt, Std.Legacy.Range.forIn_eq_forIn_range', Std.Legacy.Range.size, List.range',
    List.forIn_cons, List.forIn_nil, Nat.zero_add, Nat.add_zero,
    show t < data.size by omega, show t + 1 < data.size by omega, show t + (1 + 1) < data.size by omega,
    show t + (1 + 1 + 1) < data.size by omega, dite_true]
  simp only [bind, Except.bind, pure, Except.pure, lev, digits_succ, Nat.reducePow, Nat.reduceMul, Nat.reduceAdd,
    Nat.add_zero, getElem!_pos data t (by omega), getElem!_pos data (t + 1) (by omega),
    getElem!_pos data (t + 2) (by omega), getElem!_pos data (t + 3) (by omega),
    show digits 8 (fun k => data[t + k]!.toNat) 0 = 0 from rfl, Nat.zero_add]

theorem u32le_short (data : ByteArray) (t : Nat) (h : data.size < t + 4) (v) : u32le data t ≠ .ok v := by
  have : ¬ t < data.size ∨ (t < data.size ∧ ¬ t + 1 < data.size) ∨ (t + 1 < data.size ∧ ¬ t + (1 + 1) < data.size) ∨
      (t + (1 + 1) < data.size ∧ ¬ t + (1 + 1 + 1) < data.size) := by omega
  simp only [u32le, byteAt, Std.Legacy.Range.forIn_eq_forIn_range', Std.Legacy.Range.size, List.range',
    List.forIn_cons]
  rcases this with h0 | ⟨h0, h1⟩ | ⟨h0, h1⟩ | ⟨h0, h1⟩
  · simp [h0, bind, Except.bind]
  · simp [h0, h1, bind, Except.bind, pure, Except.pure]
  · simp [h0, h1, show t < data.size by omega, bind, Except.bind, pure, Except.pure]
  · simp [h0, h1, show t < data.size by omega, show t + 1 < data.size by omega, bind, Except.bind, pure, Except.pure]

/-- The spec's member past a header that ends within the input: the blocks
from there, then the trailer. -/
theorem gzipAt_run (data : ByteArray) (t : Nat) {W : Nat} {h : GzipHeader} {i : Nat}
    (hh : gzipHeader data t = .ok (h, i)) (hi : i ≤ data.size) :
    gzipAt data t W = match inflateRun data i W with
      | .ok () st => do
        if (← u32le data ((st.pos + 7) / 8)) != crc32 st.out then throw .checksumMismatch
        if (← u32le data ((st.pos + 7) / 8 + 4)) != st.out.size.toUInt32 then throw .sizeMismatch
        return (st.out, (st.pos + 7) / 8 + 8)
      | .error e _ => .error e := by
  simp only [gzipAt, gzipHeaderEnd_eq, hh, rawAt, inflateAt, bind, Except.bind, pure, Except.pure,
    show ¬i > data.size by omega, ↓reduceIte]
  rcases inflateRun data i W with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> rfl

/-- The spec fails a member whose header fails or ends past the input. -/
theorem gzipAt_past (data : ByteArray) (t : Nat) {W : Nat} (h : ∀ h i, gzipHeader data t = .ok (h, i) → data.size < i)
    (r) : gzipAt data t W ≠ .ok r := by
  simp only [gzipAt, gzipHeaderEnd_eq, bind, Except.bind]
  rcases hh : gzipHeader data t with e | ⟨hd, i⟩
  · simp
  · have := h _ _ hh
    simp [this, pure, Except.pure, throw, throwThe, MonadExceptOf.throw]

/-- Where the spec decodes a member under a window of at most 32 KiB, it decodes
it the same under 32 KiB. -/
theorem gzipAt_widens {data : ByteArray} {t W : Nat} {r : ByteArray × Nat} (hW : W ≤ 32768)
    (h : gzipAt data t W = .ok r) : gzipAt data t = .ok r := by
  rcases hh : gzipHeader data t with e | ⟨hd, i⟩
  · simp [gzipAt, gzipHeaderEnd_eq, hh, bind, Except.bind] at h
  by_cases hi : i ≤ data.size
  · rw [gzipAt_run data t hh hi] at h ⊢
    rcases hR : inflateRun data i W with ⟨⟨⟩, st⟩ | ⟨e, st⟩ <;> rw [hR] at h
    · rw [Zlib.Window.inflateRun_widens hW hR]
      exact h
    · cases h
  · exact absurd h (gzipAt_past data t (fun hd' i' h' => by rw [hh] at h'; cases h'; omega) r)

/-- What the spec's trailer accepts: the CRC-32 of `out`, then its size. -/
theorem tail_ok (data out : ByteArray) (q : Nat) (r : ByteArray × Nat)
    (h : (do
        if (← u32le data q) != crc32 out then throw .checksumMismatch
        if (← u32le data (q + 4)) != out.size.toUInt32 then throw .sizeMismatch
        return (out, q + 8) : Except Error (ByteArray × Nat)) = .ok r) :
    u32le data q = .ok (crc32 out) ∧ u32le data (q + 4) = .ok out.size.toUInt32 ∧ r = (out, q + 8) := by
  simp only [bind, Except.bind] at h
  rcases h1 : u32le data q with _ | v1 <;> rw [h1] at h
  · cases h
  dsimp only at h
  by_cases c1 : (v1 != crc32 out) = true
  · simp [c1, throw, throwThe, MonadExceptOf.throw] at h
  simp only [c1, Bool.false_eq_true, ↓reduceIte] at h
  rcases h2 : u32le data (q + 4) with _ | v2 <;> rw [h2] at h
  · cases h
  dsimp only at h
  by_cases c2 : (v2 != out.size.toUInt32) = true
  · simp [c2, throw, throwThe, MonadExceptOf.throw] at h
  simp only [c2, Bool.false_eq_true, ↓reduceIte, pure, Except.pure, Except.ok.injEq] at h
  simp only [bne_iff_ne, ne_eq, Decidable.not_not] at c1 c2
  exact ⟨by rw [c1], by rw [c2], h.symm⟩

section
variable {input : Input} {data : ByteArray} {Pi mi Q : Nat} {o : Output} {base s mx Lc F : Nat} {pre : ByteArray}
  {E : List (Nat × Nat)}

/-- `decode_whole` decodes the gzip member at `t` as `gzipAt` does, and keeps
its header where the stream keeps one. -/
theorem decode_whole_gzip (L : Loop input data 0 Pi mi Q o base s mx Lc 32768 F pre) {t : Nat}
    (hc : ∀ h i, gzipHeader data t = .ok (h, i) → CapOk (inflateRun data i) s Lc) {z : IS} {bytes : Arr} {st : St}
    (fr : Fresh data Q .Gzip z o bytes s st) (hpart : z.part = .Header)
    (hw0 : z.keeps_header = true → z.header.extra.used = 0 ∧ z.header.name.used = 0 ∧ z.header.comment.used = 0)
    (ht : t + 10 ≤ data.size) (hds : 4 * data.size + 8 < 2 ^ 30) (hs : s ≤ mx) (hFo : 2 ^ 31 < F) :
    Reaches F («core:deflate/core:deflate/InflateStream::decode_whole» z input (Int32.ofNat t))
      (OutG base s pre (blks Pi mi Q) E (Kept data 0 Pi Q st) bytes .empty)
      (WDone .Gzip data t Pi mi Q z o base s mx pre E
        (fun w => ∀ h i, gzipHeader data t = .ok (h, i) → HdrW z.keeps_header z.header w h)) := by
  refine decode_whole_of L.hil (by rw [fr.hfmt]; simpa [least] using ht) (by omega) (decode_parts_of ?_)
  intro mem hmem
  have hm : Holds Pi data 0 data.size mem := (OutG.fr hmem).whole
  have hww : withWin o o.window = o := rfl
  refine stage_header (z0 := startAt z t data.size) L.hpi L.hil fr.hfmt hpart rfl rfl hm hw0 ht hds (by omega)
    (G := F) (by omega) ?_ ?_ mem rfl
  · intro h i w G' hH hi hW hG'
    have hspec := gzipAt_run data t (W := 32768) hH hi
    have hHd : ∀ h' i', gzipHeader data t = .ok (h', i') → HdrW z.keeps_header z.header w h' := by
      intro h' i' hh'; rw [hH] at hh'; cases hh'; exact hW
    have hst1 : (hz (startAt z t data.size) i .Body w).state = seekIn st data 0 (i * 8) 0 := by
      simp only [hz, startAt, fr.hst, seekIn_zero]
      exact seek_start st data i fr.hhold fr.hbits fr.hB.he
    refine (loopN_step' (P := fun m => m = mem) (show 1 ≤ G' by omega) (S' := fun s' mem => ∃ z' : IS, s' = ({ z' with
        part := if z'.format == «core:deflate/Format».Raw then «core:deflate/Part».End else .Trailer },
        (default : RU)) ∧
      BodyDone data 0 Pi mi Q (hz (startAt z t data.size) i .Body w) o base s mx 32768 pre E (inflateRun data i)
        (restFrom data 32768 ⟨i * 8, .empty⟩) (.Ok, z') mem)
      ?_ ?_)
    · rw [parts_body input _ default rfl]
      refine Reaches.bind (Reaches.mono (decode_body_runs L (inflateRun data i) (hc h i hH) _ hst1
        (by simp only [hz, startAt, fr.hout]) fr.hblk fr.hB ⟨by omega, by omega, by omega, by omega⟩
        (Nat.zero_le _) (by decide) hs rfl (by simp [hz, startAt, fr.hck, fr.hfmt]) fr.htot hFo) (fun m e => e ▸ hmem) fun _ _ h => h) ?_
      rintro ⟨r, z'⟩ mem' hD
      rcases r with _ | e
      · exact ⟨_, mem', rfl, z', rfl, hD⟩
      · refine ⟨_, mem', rfl, ?_⟩
        obtain ⟨he, st', o', blk, lb, bytes', out', ck, tot, rfl, hc', hm', rfl, hO, -⟩ := hD
        refine ⟨rfl, ?_⟩
        dsimp only
        refine ⟨fun _ => ⟨fun h => (nomatch h), fun h => (nomatch h)⟩, fun e' he' =>
          ⟨?_, st', bytes', out', o.window, blk, lb, .Body, ck, tot, w, rfl, hc', hm', OutG.imp hO piece_zero.mp⟩⟩
        intro r hr
        simp only [specFmt, decodeAt, hspec] at hr
        revert he hr
        rcases inflateRun data i with ⟨⟨⟩, ⟨pos', out''⟩⟩ | ⟨err, st''⟩
        · rintro ⟨h1, rfl⟩ hr
          obtain ⟨-, -, rfl⟩ := tail_ok data _ _ r hr
          exact ⟨h1, he' fun h => nomatch h⟩
        · intro _ hr; cases hr
    · rintro ⟨Z2, r2⟩ mem' ⟨z', hz2, hD⟩
      obtain ⟨st0, pos, b, out, bytes', hR, hs', hB', hf', -, hb', hz', hO⟩ := hD
      simp only [Prod.mk.injEq] at hz2
      obtain ⟨hZ, rfl⟩ := hz2
      have hq8 : (pos + 7) / 8 * 8 / 8 = (pos + 7) / 8 := Nat.mul_div_cancel _ (by decide)
      have hqd : (pos + 7) / 8 ≤ data.size := by obtain ⟨-, h1, h2, -⟩ := hf'; omega
      have hst2 : Z2.state = seek st0 data ((pos + 7) / 8 * 8) 0 := by rw [hZ, hz', seekIn_zero]; rfl
      have hf2 : Z2.format = .Gzip := by rw [hZ, hz']; exact fr.hfmt
      have hn2 : Z2.state.next = Int32.ofNat ((pos + 7) / 8) := by
        rw [hst2]; simp only [seek_next, Nat.add_zero, hq8]
      have he2 : Z2.state.«end» = Int32.ofNat data.size := by rw [hst2]; exact hB'.he
      have hpt : Z2.part = .Trailer := by
        rw [hZ, hz']; simp only [withB, hz, startAt, fr.hfmt]; rfl
      have hck2 : Z2.checksum = crc32 out := by rw [hZ, hz']; simp [chkOf, hz, startAt, fr.hfmt]
      have htot2 : Z2.total = UInt32.ofNat out.size := by rw [hZ, hz']
      have hout2 : Z2.output = outWith o bytes' (s + out.size) := by rw [hZ, hz']; rfl
      have hsm : Z2.format = z.format ∧ Z2.window = z.window ∧ Z2.«$moved» = z.«$moved» ∧
          Z2.unread = z.unread ∧ Z2.staging = z.staging ∧ Z2.failed = z.failed ∧
          Z2.keeps_header = z.keeps_header ∧ Z2.header = w := by
        rw [hZ, hz']; exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
      obtain ⟨hs1, hs2, hs4, hs5, hs8, hs6, hs7, hs3⟩ := hsm
      obtain ⟨r3, hy3, hok3, hsh3⟩ := check_trailer_gzip (F := F) L.hpi L.hil Z2 hf2 hn2 he2 hqd (by omega)
      rw [hR] at hspec
      dsimp only at hspec
      have hP2 : ∀ m, m = mem' → Holds Pi data 0 data.size m := fun _ h => h ▸ (OutG.fr hO).whole
      have hstop : ∀ Z : IS, Z.format = z.format → Z.window = z.window → Z.«$moved» = z.«$moved» →
          Z.unread = z.unread → Z.staging = z.staging → Z.failed = z.failed → Z.keeps_header = z.keeps_header →
          Z =
            { z with
              state := Z.state, output := Z.output, part := Z.part, block := Z.block,
              last_block := Z.last_block, checksum := Z.checksum, total := Z.total, header := Z.header } := by
        intro Z a1 a2 a3 a4 ag a5 a6
        cases z; cases Z
        simp only at a1 a2 a3 a4 ag a5 a6 ⊢
        subst a1 a2 a3 a4 ag a5 a6
        rfl
      have herr3 : ∀ e : «core:deflate/DeflateError», (∀ r, gzipAt data t ≠ .ok r) → ∀ Z : IS,
          Z.format = z.format → Z.window = z.window → Z.«$moved» = z.«$moved» → Z.unread = z.unread →
          Z.staging = z.staging → Z.failed = z.failed → Z.keeps_header = z.keeps_header →
          Z.output = outWith o bytes' (s + out.size) →
          Z.state.codes = codesAt Q → Z.state.«$moved» = false →
          (e = .TruncatedDeflateData → Z.part ≠ .Header ∧ Z.part ≠ .End) →
          (1, (Z, (.Err e : RU))).1 = 1 ∧ ((e = .TruncatedDeflateData → Z.part ≠ .Header ∧ Z.part ≠ .End) ∧
            ∀ e', (e ≠ .TruncatedDeflateData → e' = e) →
              WDone .Gzip data t Pi mi Q z o base s mx pre E
                (fun w => ∀ h i, gzipHeader data t = .ok (h, i) → HdrW z.keeps_header z.header w h) (.Err e', Z) mem') :=
        fun e hno Z a1 a2 a3 a4 ag a5 a6 ho hcz hmz hpz => ⟨rfl, hpz, fun _ _ => ⟨fun r hr => absurd hr (hno r),
          Z.state, bytes', out, o.window, Z.block, Z.last_block, Z.part, Z.checksum, Z.total, Z.header,
          by rw [hww, ← ho]; exact hstop Z a1 a2 a3 a4 ag a5 a6, hcz, hmz,
          OutG.imp hO Kept.whole⟩⟩
      have hsk : (skip Z2 8).state.codes = codesAt Q ∧ (skip Z2 8).state.«$moved» = false := by
        simp only [skip, hst2]; exact ⟨hB'.hc, hB'.hm⟩
      have htail : ∀ r, gzipAt data t = .ok r → u32le data ((pos + 7) / 8) = .ok (crc32 out) ∧
          u32le data ((pos + 7) / 8 + 4) = .ok out.size.toUInt32 ∧ r = (out, (pos + 7) / 8 + 8) :=
        fun r hr => tail_ok data _ _ r (by rw [hspec] at hr; exact hr)
      by_cases h8 : (pos + 7) / 8 + 8 ≤ data.size
      · obtain rfl := hok3 h8
        by_cases hc3 : (Z2.checksum != UInt32.ofNat (lev data ((pos + 7) / 8) 4)) = true
        · simp only [hc3, ↓reduceIte] at hy3
          refine (loopN_step' (P := fun m => m = mem') (S' := fun _ _ => False) (by omega) ?_
            fun _ _ h => h.elim) mem' rfl
          rw [parts_trailer input Z2 default hpt]
          refine Reaches.bind_returns hy3 hP2 (reaches_pure fun m hm => ?_)
          subst hm
          refine herr3 _ (fun r hr => ?_) _ hs1 hs2 hs4 hs5 hs8 hs6 hs7 hout2 hsk.1 hsk.2 fun h => (nomatch h)
          obtain ⟨h1, -, -⟩ := htail r hr
          rw [u32le_ok data _ (by omega)] at h1
          rw [hck2, ← Except.ok.inj h1, bne_self_eq_false] at hc3
          cases hc3
        · simp only [hc3, Bool.false_eq_true, ↓reduceIte] at hy3
          by_cases hs3' : (Z2.total != UInt32.ofNat (lev data ((pos + 7) / 8 + 4) 4)) = true
          · simp only [skip, hs3', ↓reduceIte] at hy3
            refine (loopN_step' (P := fun m => m = mem') (S' := fun _ _ => False) (by omega) ?_
              fun _ _ h => h.elim) mem' rfl
            rw [parts_trailer input Z2 default hpt]
            refine Reaches.bind_returns hy3 hP2 (reaches_pure fun m hm => ?_)
            subst hm
            refine herr3 _ (fun r hr => ?_) _ hs1 hs2 hs4 hs5 hs8 hs6 hs7 hout2 hsk.1 hsk.2 fun h => (nomatch h)
            obtain ⟨-, h2, -⟩ := htail r hr
            rw [u32le_ok data _ h8] at h2
            rw [htot2, Except.ok.inj h2, show out.size.toUInt32 = UInt32.ofNat out.size from rfl,
              bne_self_eq_false] at hs3'
            cases hs3'
          · simp only [skip, hs3', Bool.false_eq_true, ↓reduceIte] at hy3
            refine (loopN_step' (P := fun m => m = mem')
              (S' := fun s' m => s' = ({ skip Z2 8 with part := .End }, default) ∧ m = mem') (by omega) ?_ ?_) mem' rfl
            · rw [parts_trailer input Z2 default hpt]
              exact Reaches.bind_returns hy3 hP2 (reaches_pure fun m hm => ⟨rfl, hm⟩)
            · rintro _ m ⟨rfl, rfl⟩
              refine loop_end (P := fun x => x = m) (by omega) rfl ?_ m rfl
              rintro _ rfl
              refine ⟨rfl, ?_⟩
              dsimp only
              have hst3 : (skip Z2 8).state = { st0 with next := Int32.ofNat ((pos + 7) / 8 + 8), hold := 0, bits := 0 } := by
                simp only [skip, hst2, seek_next, Nat.add_zero, hq8, show (8 : Int32) = Int32.ofNat 8 from rfl, i32_add]
                rfl
              have hc3' : (UInt32.ofNat (lev data ((pos + 7) / 8) 4) != crc32 out) = false := by
                rw [bne_comm, ← hck2]; exact Bool.not_eq_true _ ▸ hc3
              have hs3'' : (UInt32.ofNat (lev data ((pos + 7) / 8 + 4) 4) != out.size.toUInt32) = false := by
                rw [bne_comm, show out.size.toUInt32 = Z2.total by rw [htot2]]; exact Bool.not_eq_true _ ▸ hs3'
              have hE := ended_of (z := z) (z' := { skip Z2 8 with part := .End }) hs1 hs2 hs4 hs5 hs8 hs6 hs7 rfl
                (by rw [hZ, hz']; rfl) (O := outWith (withWin o o.window) bytes' (s + out.size)) hout2
              refine ⟨out, (pos + 7) / 8 + 8, _, bytes', o.window, _, _, _, _, ?_, ?_, hs', hE.trans (by rw [hst3]),
                base_pos (st := st0) _ _ _ hB', rfl, rfl, ?_, OutG.imp hO fun h => kept_pos (st := st0) _ st0.«end» _ _ h,
                fun _ => rfl, h8⟩
              · simp only [specFmt, decodeAt, hspec, u32le_ok data _ (show (pos + 7) / 8 + 4 ≤ data.size by omega),
                  u32le_ok data _ h8, bind, Except.bind, hc3', hs3'', Bool.false_eq_true, ↓reduceIte, pure, Except.pure]
              · have hn3 : (skip Z2 8).state.next = Int32.ofNat ((pos + 7) / 8 + 8) := by rw [hst3]
                exact hn3
              · intro h' i' hh
                show HdrW _ _ Z2.header h'
                rw [hs3]
                exact hHd h' i' hh
      · obtain rfl := hsh3 (by omega)
        refine (loopN_step' (P := fun m => m = mem') (S' := fun _ _ => False) (by omega) ?_
          fun _ _ h => h.elim) mem' rfl
        rw [parts_trailer input Z2 default hpt]
        refine Reaches.bind_returns hy3 hP2 (reaches_pure fun m hm => ?_)
        subst hm
        refine herr3 _ (fun r hr => ?_) _ hs1 hs2 hs4 hs5 hs8 hs6 hs7 hout2 (by rw [hst2]; exact hB'.hc)
          (by rw [hst2]; exact hB'.hm) fun _ => ⟨by rw [hpt]; exact fun h => (nomatch h),
            by rw [hpt]; exact fun h => (nomatch h)⟩
        obtain ⟨-, h2, -⟩ := htail r hr
        exact u32le_short data _ (by omega) _ h2
  · intro e q pt w' hpe hfail
    refine ⟨rfl, ?_⟩
    dsimp only
    refine ⟨hpe, fun e' _ => ⟨fun r hr => absurd hr (gzipAt_past data t hfail r),
      (hz (startAt z t data.size) q pt w').state, bytes, .empty, o.window,
      z.block, z.last_block, pt, z.checksum, z.total, w', ?_, ?_, ?_, OutG.imp hmem Kept.whole⟩⟩
    · simp only [hz, startAt, Nat.add_zero, ByteArray.size_empty]
      rw [hww, ← fr.hout]
    · simp only [hz, startAt, fr.hst]; exact fr.hB.hc
    · simp only [hz, startAt, fr.hst]; exact fr.hB.hm

end

end TranslatedInflateGzip
