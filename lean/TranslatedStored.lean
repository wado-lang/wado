import TranslatedMatcher
import TranslatedGzipWrite
import Zlib.ContainerWrite

open Wado Translated Zlib Encode BlockWrite ContainerWrite TranslatedStep TranslatedGzipWrite TranslatedMatcher

/-!
# `deflate_stored` writes stored blocks of section 3.2.4
-/

namespace TranslatedStored

theorem lsbBits_add (a b : Nat) : ∀ v, lsbBits v (a + b) = lsbBits v a ++ lsbBits (v / 2 ^ a) b := by
  induction a with
  | zero => intro v; simp [lsbBits]
  | succ a ih =>
    intro v
    rw [show a + 1 + b = (a + b) + 1 by omega, lsbBits, lsbBits, ih, Nat.div_div_eq_div_mul, Nat.pow_succ,
      Nat.mul_comm (2 ^ a) 2]
    rfl

theorem lsbBits_mod (n : Nat) : ∀ v, lsbBits (v % 2 ^ n) n = lsbBits v n := by
  induction n with
  | zero => intro v; rfl
  | succ n ih =>
    intro v
    simp only [lsbBits]
    congr 1
    · rw [Nat.pow_succ', Nat.mod_mul_right_mod]
    · rw [Nat.pow_succ', Nat.mod_mul_right_div_self, ih]

theorem lsb16 (n : Nat) : lsbBits n 16 = bytesBits [leByte n 0, leByte n 1] := by
  have h0 : (leByte n 0).toNat = n % 2 ^ 8 := by
    simp [leByte, Nat.toUInt8, UInt8.toNat_ofNat']
  have h1 : (leByte n 1).toNat = n / 2 ^ 8 % 2 ^ 8 := by
    simp [leByte, Nat.toUInt8, UInt8.toNat_ofNat']
  simp only [bytesBits, List.flatMap_cons, List.flatMap_nil, List.append_nil, h0, h1, lsbBits_mod]
  exact lsbBits_add 8 8 n

/-- The header byte of a stored block written on a byte boundary: BFINAL,
BTYPE 00, and the five bits up to the boundary. -/
def first (final : Bool) : UInt8 := if final then 1 else 0

/-- The five bytes before a stored block's data: its header byte, then LEN and
NLEN, least significant byte first. -/
def hdr (final : Bool) (c : List UInt8) : List UInt8 :=
  [first final, leByte c.length 0, leByte c.length 1, leByte (c.length ^^^ 0xFFFF) 0,
    leByte (c.length ^^^ 0xFFFF) 1]

theorem stored_bits (final : Bool) (c : List UInt8) :
    storedBlock 0 final c = bytesBits (hdr final c ++ c) := by
  simp only [storedBlock, lsb16, hdr, bytesBits, List.flatMap_append, List.flatMap_cons, List.flatMap_nil,
    List.append_nil]
  cases final <;> simp [first, lsbBits, padBits]

/-- The input in pieces of at most 65535 bytes, as `deflate_stored` cuts it:
one piece, empty or not, where the input fits. -/
def chunks (x : List UInt8) : List (List UInt8) :=
  if x.length ≤ 65535 then [x] else x.take 65535 :: chunks (x.drop 65535)
termination_by x.length

/-- The bytes of stored blocks of the pieces, the last one final. -/
def storedBytes : List (List UInt8) → List UInt8
  | [] => []
  | [c] => hdr true c ++ c
  | c :: rest => hdr false c ++ c ++ storedBytes rest

theorem bytesBits_append (a b : List UInt8) : bytesBits (a ++ b) = bytesBits a ++ bytesBits b := by
  simp [bytesBits]

theorem stored_stream : ∀ cs : List (List UInt8), stream 0 (cs.map .stored) = bytesBits (storedBytes cs)
  | [] => by simp [stream, storedBytes, bytesBits]
  | [c] => by simp [stream, storedBytes, Block.bits, stored_bits]
  | c :: d :: r => by
    have ih := stored_stream (d :: r)
    have hlen : (Block.bits 0 false (.stored c)).length = 8 * (5 + c.length) := by
      simp [Block.bits, stored_bits, bytesBits_length, hdr]; omega
    rw [List.map_cons, stream, hlen, Nat.zero_add, stream_byte, ih]
    · simp [Block.bits, stored_bits, storedBytes, bytesBits_append]
    · simp

theorem chunks_ne (x : List UInt8) : chunks x ≠ [] := by
  rw [chunks]; split <;> simp

theorem chunks_short (x : List UInt8) : ∀ c ∈ chunks x, c.length < 65536 := by
  intro c hc
  rw [chunks] at hc
  split at hc
  · simp at hc; subst hc; omega
  · simp only [List.mem_cons] at hc
    rcases hc with rfl | hc
    · simp; omega
    · exact chunks_short (x.drop 65535) c hc
termination_by x.length
decreasing_by simp; omega

theorem chunks_flatten (x : List UInt8) : (chunks x).flatten = x := by
  rw [chunks]
  split
  · simp
  · simp only [List.flatten_cons, chunks_flatten (x.drop 65535), List.take_append_drop]
termination_by x.length
decreasing_by simp; omega

theorem storedBytes_cons (c : List UInt8) (rest : List (List UInt8)) (h : rest ≠ []) :
    storedBytes (c :: rest) = hdr false c ++ c ++ storedBytes rest := by
  cases rest with
  | nil => exact absurd rfl h
  | cons d r => rfl

theorem storedBytes_length (x : List UInt8) : (storedBytes (chunks x)).length ≤ 2 * x.length + 5 := by
  rw [chunks]
  split
  · simp [storedBytes, hdr]; omega
  · rw [storedBytes_cons _ _ (chunks_ne _)]
    have := storedBytes_length (x.drop 65535)
    simp [hdr] at this ⊢; omega
termination_by x.length
decreasing_by simp; omega

abbrev Bytes := «core:prelude/list.wado/List<u8>»

theorem leBytes_two (v : Nat) : leBytes v 2 = bytesOf [leByte v 0, leByte v 1] := rfl

/-- The range `[a, b)` of a list, as a slice over its array. -/
theorem range_slice (input : Bytes) (n a b : Nat) (hu : input.used = Int32.ofNat n) (hab : a ≤ b) (hb : b ≤ n)
    (hn : n < 2 ^ 31) :
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<core:prelude/range.wado/RangeExclusive<i32>>::index_value»
      input { start := Int32.ofNat a, «end» := Int32.ofNat b } = pure ⟨input.repr, Int32.ofNat a, Int32.ofNat b⟩ := by
  simp only [«core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<core:prelude/range.wado/RangeExclusive<i32>>::index_value»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/slice.wado/AsSlice::slice»,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/slice.wado/AsSlice::as_slice»,
    «core:prelude/slice.wado/core:prelude/slice.wado/Slice<u8>::internal_new», hu, pure_bind, i32_lit]
  rw [slice_slice _ 0 n a b hab (by omega) (by omega) hn]
  simp

/-- One stored block's bytes: its header byte `v`, LEN and NLEN, then `len`
bytes of the input from `p`. -/
theorem chunk_write {β : Type} (out : Bytes) (A : List UInt8) (hA : Filled out (bytesOf A)) (input : Bytes)
    (x : List UInt8) (hin : TranslatedInflateZlib.Rep input (bytesOf x)) (p len : Nat) (hpl : p + len ≤ x.length)
    (hlen : len < 65536) (hs : A.length + len + 5 < 2 ^ 28) (v : UInt8) (F : Nat) (hF : 2 < F) (H : Mem → Prop)
    (k : Unit × Bytes → M β) (R : β → Prop)
    (hk : ∀ out', Filled out' (bytesOf (A ++ (v :: [leByte len 0, leByte len 1, leByte (len ^^^ 0xFFFF) 0,
      leByte (len ^^^ 0xFFFF) 1] ++ (x.drop p).take len))) → ∃ b, R b ∧ Yields F (k ((), out')) b H) :
    ∃ b, R b ∧ Yields F («core:prelude/list.wado/core:prelude/list.wado/List<u8>::push» out v >>= fun y =>
      «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u16>» y.snd
        (Wado.cast (Int32.ofNat len)) >>= fun y =>
      «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u16>» y.snd
        (Wado.cast (Int32.ofNat len ^^^ Int32.ofNat 65535)) >>= fun y =>
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/IndexValue<core:prelude/range.wado/RangeExclusive<i32>>::index_value»
        input { start := Int32.ofNat p, «end» := Int32.ofNat (p + len) } >>= fun s =>
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend_from_slice» y.snd s >>= k) b H := by
  have hxs : (bytesOf x).size = x.length := bytesOf_size x
  have hn := hin.h30
  have hA0 : (bytesOf A).size = A.length := bytesOf_size A
  have hxor : len ^^^ 65535 < 2 ^ 16 := Nat.xor_lt_two_pow (by omega) (by decide)
  have h1s : ({ data := #[v] } : ByteArray).size = 1 := rfl
  obtain ⟨l1, e1, h1⟩ := push_ok out _ v hA (by omega)
  obtain ⟨l2, y2, h2⟩ := push_le16_ok F hF l1 _ (UInt16.ofNat len) h1
    (by simp only [ByteArray.size_append, h1s, hA0]; omega)
  obtain ⟨l3, y3, h3⟩ := push_le16_ok F hF l2 _ (UInt16.ofNat (len ^^^ 65535)) h2
    (by simp only [ByteArray.size_append, h1s, hA0, leBytes_size]; omega)
  let c := (x.drop p).take len
  have hc : c.length = len := by simp [c]; omega
  obtain ⟨l4, e4, h4⟩ := extend_from_slice_ok l3 _ (bytesOf c) input.repr p h3
    (by rw [bytesOf_size, hc]; have := hin.hsz; omega)
    (fun j hj => by
      rw [bytesOf_size, hc] at hj
      rw [hin.hd (p + j) (by omega), bytesOf_get, bytesOf_get]
      simp only [c, List.getElem!_eq_getElem?_getD, List.getElem?_take, List.getElem?_drop, hj, ↓reduceIte])
    (by rw [bytesOf_size, hc]; omega)
    (by simp only [ByteArray.size_append, h1s, hA0, leBytes_size, bytesOf_size, hc]; omega)
  rw [bytesOf_size, hc] at e4
  rw [show ({ data := #[v] } : ByteArray) = bytesOf [v] from rfl, UInt16.toNat_ofNat', UInt16.toNat_ofNat',
    Nat.mod_eq_of_lt (show len < 2 ^ 16 by omega), Nat.mod_eq_of_lt hxor, leBytes_two, leBytes_two,
    bytesOf_append, bytesOf_append, bytesOf_append, bytesOf_append] at h4
  obtain ⟨b, hb, hy⟩ := hk l4 (by simpa [c] using h4)
  refine ⟨b, hb, ?_⟩
  rw [e1, pure_bind, cast_i32_u16 len (by omega), i32_xor len 65535 (by omega) (by omega),
    cast_i32_u16 _ hxor]
  refine Yields.bind (y2.mono fun _ _ => trivial) (Yields.bind (y3.mono fun _ _ => trivial) ?_)
  rw [range_slice input x.length p (p + len) hin.hu (by omega) hpl (by omega), pure_bind, e4, pure_bind]
  exact hy

theorem i32_div (a b : Nat) (ha : a < 2 ^ 31) (hb : b < 2 ^ 31) (hb0 : 0 < b) :
    (WDiv.div (Int32.ofNat a) (Int32.ofNat b) : M Int32) = pure (Int32.ofNat (a / b)) := by
  have hne : Int32.ofNat b ≠ 0 := by
    intro e; have := congrArg Int32.toInt e
    rw [Int32.toInt_ofNat_of_lt hb] at this; simp at this; omega
  have hmin : Int32.ofNat a ≠ Int32.minValue := by
    intro e; have := congrArg Int32.toInt e
    rw [Int32.toInt_ofNat_of_lt ha] at this; simp at this
  have hmin' : (Int32.ofNat a == Int32.minValue) = false := by simp [hmin]
  simp only [WDiv.div, beq_iff_eq, hne, ↓reduceIte, hmin', Bool.false_and, Bool.false_eq_true]
  congr 1
  apply Int32.toInt_inj.mp
  rw [Int32.toInt_div, Int32.toInt_ofNat_of_lt ha, Int32.toInt_ofNat_of_lt hb,
    Int32.toInt_ofNat_of_lt (Nat.lt_of_le_of_lt (Nat.div_le_self a b) ha)]
  simp only [Int.tdiv]
  have hq : a / b < 2 ^ 31 := Nat.lt_of_le_of_lt (Nat.div_le_self a b) ha
  generalize a / b = q at hq ⊢
  simp only [Int.bmod, Int.ofNat_eq_natCast]
  split <;> omega

/-- `deflate_stored` writes the input as stored blocks of at most 65535 bytes
each, the last one final. -/
theorem deflate_stored_ok (input : Bytes) (x : List UInt8) (hin : TranslatedInflateZlib.Rep input (bytesOf x))
    (hx : x.length < 2 ^ 27) (F : Nat) (hF : x.length / 65535 + 3 < F) (H : Mem → Prop) :
    ∃ out, Yields F («core:zlib/deflate_stored» input) out H ∧ Filled out (bytesOf (storedBytes (chunks x))) := by
  have hxs : (bytesOf x).size = x.length := bytesOf_size x
  have hu := hin.hu
  rw [hxs] at hu
  obtain ⟨n, hn⟩ : ∃ n, x.length = n := ⟨_, rfl⟩
  rw [hn] at hu hx hF
  obtain ⟨ewc, hwc⟩ := with_capacity_ok (n + (n / 65535 + 1) * 5) (by omega)
  let I : Bytes × Int32 → Prop := fun s => ∃ k A, s.2 = Int32.ofNat (65535 * k) ∧ 65535 * k ≤ n ∧
    (65535 * k < n ∨ k = 0) ∧ A.length = 65540 * k ∧ Filled s.1 (bytesOf A) ∧
    A ++ storedBytes (chunks (x.drop (65535 * k))) = storedBytes (chunks x)
  let μ : Bytes × Int32 → Nat := fun s => (n - s.2.toBitVec.toNat) / 65535 + 1
  let Q : Nat × (Bytes × Int32) → Prop := fun r => Filled r.2.1 (bytesOf (storedBytes (chunks x)))
  suffices hs : ∃ out, Filled out (bytesOf (storedBytes (chunks x))) ∧
      Yields F («core:zlib/deflate_stored» input) out H by
    obtain ⟨out, h1, h2⟩ := hs
    exact ⟨out, h2, h1⟩
  simp only [«core:zlib/deflate_stored», «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu,
    «core:zlib/STORED_MAX», i32_lit, pure_bind, i32_div n 65535 (by omega) (by omega) (by omega), i32_add, i32_mul,
    ewc]
  refine loop_bind_measure (_, Int32.ofNat 0) _ _ I μ Q F ?_
    ⟨0, [], rfl, Nat.zero_le _, Or.inr rfl, rfl, hwc, by simp⟩
    (by show (n - (Int32.ofNat 0).toBitVec.toNat) / 65535 + 1 < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
  · rintro ⟨out, pos⟩ ⟨k, A, hpos, hkn, hk0, hAl, hA, hAe⟩
    simp only at hpos hA; subst hpos
    have hdrop : (x.drop (65535 * k)).length = n - 65535 * k := by simp [hn]
    simp only [i32_sub n (65535 * k) hkn, i32_min (n - 65535 * k) 65535 (by omega) (by omega), pure_bind, i32_add,
      ge_iff_le]
    by_cases hlast : n - 65535 * k ≤ 65535
    · rw [Nat.min_eq_left hlast]
      simp only [i32_le n (65535 * k + (n - 65535 * k)) (by omega) (by omega),
        show n ≤ 65535 * k + (n - 65535 * k) by omega, decide_true, ↓reduceIte]
      refine chunk_write out A hA input x hin (65535 * k) (n - 65535 * k) (by omega) (by omega) (by omega) 1 F
        (by omega) H _ _ fun out' hout => ⟨_, Or.inr ⟨0, _, rfl, ?_⟩, Yields.pure _ _ _⟩
      have hc : chunks (x.drop (65535 * k)) = [x.drop (65535 * k)] := by rw [chunks]; simp only [hdrop, hlast, ↓reduceIte]
      rw [hc] at hAe
      show Filled out' (bytesOf (storedBytes (chunks x)))
      rw [← hAe]
      rw [List.take_of_length_le (by omega)] at hout
      simpa [storedBytes, hdr, first, hdrop] using hout
    · rw [Nat.min_eq_right (by omega)]
      simp only [i32_le n (65535 * k + 65535) (by omega) (by omega),
        show ¬ n ≤ 65535 * k + 65535 by omega, decide_false, Bool.false_eq_true, ↓reduceIte]
      refine chunk_write out A hA input x hin (65535 * k) 65535 (by omega) (by omega) (by omega) 0 F
        (by omega) H _ _ fun out' hout => ⟨_, Or.inl ⟨_, rfl, ?_, ?_⟩, Yields.pure _ _ _⟩
      · have hc : chunks (x.drop (65535 * k)) =
            (x.drop (65535 * k)).take 65535 :: chunks ((x.drop (65535 * k)).drop 65535) := by
          rw [chunks]; simp only [hdrop, show ¬ n - 65535 * k ≤ 65535 by omega, ↓reduceIte]
        rw [hc, storedBytes_cons _ _ (chunks_ne _), List.drop_drop] at hAe
        refine ⟨k + 1, _, ?_, by omega, by omega, ?_, hout, ?_⟩
        · show Int32.ofNat (65535 * k + 65535) = Int32.ofNat (65535 * (k + 1))
          rw [Nat.mul_succ]
        · simp [hAl]; omega
        · rw [← hAe, show 65535 * (k + 1) = 65535 * k + 65535 by omega]
          have hl : ((x.drop (65535 * k)).take 65535).length = 65535 := by simp [hdrop]; omega
          simp [hdr, first, hl]
      · show (n - (Int32.ofNat (65535 * k + 65535)).toBitVec.toNat) / 65535 + 1 <
          (n - (Int32.ofNat (65535 * k)).toBitVec.toNat) / 65535 + 1
        rw [toNat_ofNat _ (by omega), toNat_ofNat _ (by omega)]
        omega
  · rintro ⟨e, out, pos⟩ hq
    exact ⟨out, hq, Yields.pure _ _ _⟩

/-- info: 'TranslatedStored.deflate_stored_ok' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms deflate_stored_ok
/-- info: 'TranslatedStored.stored_stream' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms stored_stream
/-- info: 'TranslatedStored.storedBytes_length' depends on axioms: [propext, Quot.sound] -/
#guard_msgs in #print axioms storedBytes_length

end TranslatedStored
