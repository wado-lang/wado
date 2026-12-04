import Translated.Zlib
import Zlib.Checksum
import Wado.Lemmas

/-!
# `core:zlib`'s `crc32`, as `wado lean` translates it, equals `Zlib.crc32`

`crc32_eq` holds on every input a `ListView<u8>` can hold. The translation
builds its table on each call, from the global `CRC_TABLE`'s initializer:
`table_yields` proves that table holds `Zlib.crcTable`'s rows, eight bit steps
of each index. The loop over the bytes then takes the steps `Zlib.crcByte`
takes, and `Zlib.crc32_eq_spec` carries the result to the bit-at-a-time
definition.
-/

open Wado Translated

namespace TranslatedCrc32

abbrev Table := «core:prelude/list.wado/List<u32>»

/-! ## The table -/

/-- The table after its first `i` rows are filled in. -/
def rows (i : Nat) : Array UInt32 :=
  ((List.range 256).map fun k => if k < i then Zlib.crcBit8 k.toUInt32 else 0).toArray

theorem rows_size (i : Nat) : (rows i).size = 256 := by simp [rows]

theorem replicate_set (m k : Nat) (v : UInt32) :
    (Array.replicate m v).set! k v = Array.replicate m v := by
  apply Array.ext
  · simp
  · intro j h1 h2
    simp only [Array.set!]
    rw [Array.getElem_setIfInBounds (by simpa using h2)]
    simp

theorem rows_zero : rows 0 = Array.replicate 256 0 := by
  apply Array.ext
  · simp [rows]
  · intro j h1 h2
    simp [rows]

theorem rows_set (i : Nat) :
    (rows i).set! i (Zlib.crcBit8 i.toUInt32) = rows (i + 1) := by
  apply Array.ext
  · simp [rows]
  · intro j h1 h2
    simp only [Array.set!]
    rw [Array.getElem_setIfInBounds (by rw [rows_size] at h2 ⊢; exact h2)]
    simp only [rows, List.getElem_toArray, List.getElem_map, List.getElem_range]
    by_cases h : i = j
    · subst h; simp
    · simp only [h, ↓reduceIte]
      by_cases hj : j < i
      · simp [hj, show j < i + 1 by omega]
      · simp [hj, show ¬ j < i + 1 by omega]

theorem filled_yields (F : Nat) (H : Mem → Prop) :
    Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u32>::filled» 256 0)
      ({ repr := rows 0, used := 256 } : Table) H := by
  intro mem _
  have hfill : ∀ (l : List Nat) (a : Array UInt32), a = Array.replicate 256 0 →
      l.foldl (fun acc k => acc.set! ((0 : Int32).toInt.toNat + k) (Slot.write (0 : UInt32))) a
        = Array.replicate 256 0 := by
    intro l
    induction l with
    | nil => intro a h; exact h
    | cons k l ih =>
      intro a h
      exact ih _ (by subst h; exact replicate_set _ _ _)
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u32>::filled», Builtin.array_new,
    show ¬ (256 : Int32) < 0 by decide, ↓reduceIte, show (Int32.toInt 256).toNat = 256 from rfl,
    pure_bind, Builtin.array_fill]
  simp only [Array.size_replicate]
  split
  · simp only [hfill _ _ (rfl : (Array.replicate 256 default : Array UInt32) = Array.replicate 256 0),
      pure_bind, rows_zero]
    rfl
  · exact absurd ‹_› (by decide)

/-- `n` bit steps from `c`. -/
def bits : Nat → UInt32 → UInt32
  | 0, c => c
  | n + 1, c => Zlib.crcBit (bits n c)

/-- The translation's bit step is `Zlib.crcBit`. -/
theorem bit_step (c : UInt32) :
    (if (c &&& 1) != 0 then (3988292384 : UInt32) ^^^ (c >>> 1) else c >>> 1) = Zlib.crcBit c := by
  have h : (c &&& 1).toNat = c.toNat % 2 := by
    rw [UInt32.toNat_and, show (1 : UInt32).toNat = 1 from rfl, Nat.and_one_is_mod]
  have : c &&& 1 = 0 ∨ c &&& 1 = 1 := by
    rcases Nat.mod_two_eq_zero_or_one c.toNat with e | e
    · left; apply UInt32.toNat_inj.mp; rw [h, e]; rfl
    · right; apply UInt32.toNat_inj.mp; rw [h, e]; rfl
  rcases this with e | e <;> simp [Zlib.crcBit, e]

theorem table_yields (F : Nat) (hF : 256 < F) (H : Mem → Prop) :
    Yields F build_crc_table ({ repr := rows 256, used := 256 } : Table) H := by
  simp only [build_crc_table]
  refine Yields.bind (filled_yields F H) ?_
  refine Yields.bind (loop_yields _ _
    (fun i => (({ repr := rows i, used := 256 } : Table), Int32.ofNat i)) 256 F rfl hF ?_ ?_) ?_
  · intro i hi
    have step : ∀ (c : UInt32) (n : Int32),
        (if (c &&& 1 != 0) = true then pure (Step.next ((3988292384 : UInt32) ^^^ c >>> 1, n))
          else pure (Step.next (c >>> 1, n)) : M (Step (UInt32 × Int32)))
          = pure (Step.next (Zlib.crcBit c, n)) := by
      intro c n; rw [← bit_step]; split <;> simp_all
    simp (disch := omega) only [i32_lit, i32_lt, hi, decide_true, Bool.not_true,
      Bool.false_eq_true, ↓reduceIte, cast_i32_u32, step]
    refine Yields.bind (loop_yields _ _ (fun j => (bits j (UInt32.ofNat i), Int32.ofNat j)) 8 F
      rfl (by omega) ?_ ?_) ?_
    · intro j hj
      simp (disch := omega) only [i32_lt, hj, decide_true, Bool.not_true, Bool.false_eq_true,
        ↓reduceIte, i32_add]
      exact Yields.pure _ _ _
    · simp (disch := omega) only [i32_lt, Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
      exact Yields.pure _ _ _
    · have h0 : (0 : Int32) ≤ Int32.ofNat i := by
        rw [show (0 : Int32) = Int32.ofNat 0 from rfl, i32_le _ _ (by decide) (by omega)]
        exact Nat.zero_le _
      simp (disch := omega) only [«core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
        «core:prelude/array.wado/Array<u32>^core:prelude/traits.wado/IndexAssign<i32>::index_assign»,
        i32_lt, hi, decide_true, Bool.and_true, Builtin.array_set, Int32.toInt_ofNat_of_lt,
        Int.toNat_natCast, rows_size, h0, and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
        pure_bind, i32_add, show ∀ x : UInt32, Slot.write x = x from fun _ => rfl]
      refine Yields.pure_of_eq ?_
      rw [show bits 8 (UInt32.ofNat i) = Zlib.crcBit8 i.toUInt32 from rfl, rows_set]
  · simp (disch := omega) only [i32_lit, i32_lt, Nat.lt_irrefl, decide_false, Bool.not_false,
      ↓reduceIte]
    exact Yields.pure _ _ _
  · exact Yields.pure _ _ _

theorem rows_get (n : Nat) (h : n < 256) : (rows 256)[n]? = some Zlib.crcTable[n]! := by
  rw [Zlib.crcTable, Zlib.tabulate_getElem! _ _ _ h]
  simp [rows, h]

/-- A row of the table, read through the index the loop computes. -/
theorem lookup_yields (x : UInt32) (hx : x.toNat < 256) (F : Nat) (H : Mem → Prop) :
    Yields F
      («core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexValue<i32>::index_value»
        { repr := rows 256, used := 256 } (Wado.cast x))
      Zlib.crcTable[x.toNat]! H := by
  have hc : (Wado.cast x : Int32) = Int32.ofNat x.toNat := by
    simp only [Wado.cast, WInt.toInt, WInt.ofInt, Int32.ofInt_eq_ofNat]
  simp (disch := omega) only [hc,
    «core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexValue<i32>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u32>^core:prelude/traits.wado/IndexValue<i32>::index_value$unchecked»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u32>::len», i32_lit, i32_lt, i32_le,
    Nat.zero_le, hx, decide_true, Bool.and_true, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    pure_bind, Builtin.array_get_value, Int32.toInt_ofNat_of_lt, Int.toNat_natCast, rows_get,
    Nat.not_lt_zero]
  exact Yields.pure _ _ _

/-! ## The loop over the bytes -/

theorem unchecked_yields (data : ByteArray) (buf : «core:linear/ListView<u8>») (P q len F : Nat)
    (crc : UInt32) (hp : buf.ptr = Int32.ofNat P) (hq : q + len < 2 ^ 31) (hF : max len 256 < F) :
    Yields F («crc32$unchecked» crc buf (Int32.ofNat q) (Int32.ofNat len))
      (go Zlib.crcByte data len q (crc ^^^ 0xFFFFFFFF) ^^^ 0xFFFFFFFF)
      (Viewed P data q (q + len) buf.released) := by
  have live : ∀ mem, Viewed P data q (q + len) buf.released mem → mem.cells[buf.released.id]? = some 0 :=
    fun _ h => h.2
  simp only [«crc32$unchecked», CRC_TABLE, «$init$CRC_TABLE»]
  refine Yields.bind (table_yields F (by omega) _) ?_
  refine Yields.bind (loop_yields _ _
    (fun i => (go Zlib.crcByte data i q (crc ^^^ 0xFFFFFFFF), Int32.ofNat i)) len F
    (by simp [go]) (by omega) ?_ ?_) ?_
  · intro i hi
    simp (disch := omega) only [i32_lt, hi, decide_true, Bool.not_true, Bool.false_eq_true,
      ↓reduceIte, «core:linear/core:linear/ListView<u8>::at$unchecked», i32_add, bind_assoc]
    refine Yields.bind (shared_get_false _ live) ?_
    simp only [Bool.not_false, Bool.not_true, Bool.false_eq_true, ↓reduceIte, hp, Builtin.size_of,
      show Bits.width UInt8 = 1 from rfl, i32_mul, Nat.mul_one, pure_bind]
    refine Yields.bind ((load_u8_yields P (q + i) data q (q + len) F (by omega) (by omega)).mono
      fun _ h => h.1) ?_
    refine Yields.bind (lookup_yields _ (by
      rw [UInt32.toNat_and]; exact Nat.lt_of_le_of_lt Nat.and_le_right (by decide)) F _) ?_
    simp only [i32_lit, i32_add]
    refine Yields.pure_of_eq ?_
    rw [go_succ, cast_u8_u32]
    simp only [Zlib.crcByte]
  · simp (disch := omega) only [i32_lt, Nat.lt_irrefl, decide_false, Bool.not_false, ↓reduceIte]
    exact Yields.pure _ _ _
  · exact Yields.pure _ _ _

theorem checked_yields (data : ByteArray) (buf : «core:linear/ListView<u8>») (P q len N F : Nat)
    (crc : UInt32) (hp : buf.ptr = Int32.ofNat P) (hl : buf.len = Int32.ofNat N) (hN : N < 2 ^ 31)
    (hqn : q + len ≤ N) (hF : max len 256 < F) :
    Yields F (crc32 crc buf (Int32.ofNat q) (Int32.ofNat len))
      (go Zlib.crcByte data len q (crc ^^^ 0xFFFFFFFF) ^^^ 0xFFFFFFFF)
      (Viewed P data q (q + len) buf.released) := by
  simp (disch := omega) only [crc32, hl, i32_lit, i32_le, i32_sub, Nat.zero_le, decide_true,
    Bool.true_and, show len ≤ N - q by omega, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
  exact unchecked_yields data buf P q len F crc hp (by omega) hF

/-- The translated `crc32` over every byte array a `ListView<u8>` can hold,
from any memory that holds it at the view's address and in which the view is
live, is `Zlib.crc32`'s, and leaves memory as it found it. -/
theorem crc32_eq (data : ByteArray) (buf : «core:linear/ListView<u8>») (P F : Nat)
    (hp : buf.ptr = Int32.ofNat P) (hl : buf.len = Int32.ofNat data.size)
    (hs : data.size < 2 ^ 31) (hF : max data.size 256 < F) (mem : Mem)
    (hm : Viewed P data 0 data.size buf.released mem) :
    crc32 0 buf 0 (Int32.ofNat data.size) mem F = .ok (Zlib.crc32 data, mem) := by
  rw [Zlib.crc32, foldl_go, show (0xFFFFFFFF : UInt32) = 0 ^^^ 0xFFFFFFFF from rfl]
  exact checked_yields data buf P 0 data.size data.size F 0 hp hl hs (by omega) hF mem
    (by rw [Nat.zero_add]; exact hm)

/-- info: 'TranslatedCrc32.crc32_eq' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms crc32_eq

end TranslatedCrc32
