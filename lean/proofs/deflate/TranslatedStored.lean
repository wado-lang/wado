import TranslatedMatcher
import TranslatedGzipWrite
import Zlib.ContainerWrite

open Wado Translated Zlib Encode BlockWrite ContainerWrite TranslatedStep TranslatedGzipWrite TranslatedMatcher

/-!
# `deflate_stored` writes stored blocks of section 3.2.4
-/

namespace TranslatedStored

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

/-- The input in pieces of at most 65535 bytes, as `write_stored` cuts it:
one piece, empty or not, where the input fits. -/
def chunks (x : List UInt8) : List (List UInt8) :=
  if x.length ≤ 65535 then [x] else x.take 65535 :: chunks (x.drop 65535)
termination_by x.length

/-- The bytes of stored blocks of the pieces, the last one final. -/
def storedBytes : List (List UInt8) → List UInt8
  | [] => []
  | [c] => hdr true c ++ c
  | c :: rest => hdr false c ++ c ++ storedBytes rest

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

theorem storedBytes_length (x : List UInt8) :
    (storedBytes (chunks x)).length ≤ x.length + 5 * (x.length / 65535) + 5 := by
  rw [chunks]
  split
  · simp [storedBytes, hdr]
  · rw [storedBytes_cons _ _ (chunks_ne _)]
    have := storedBytes_length (x.drop 65535)
    simp [hdr] at this ⊢; omega
termination_by x.length
decreasing_by simp; omega

open TranslatedLinear (Bytes)

theorem leBytes_two (v : Nat) : leBytes v 2 = bytesOf [leByte v 0, leByte v 1] := rfl

open TranslatedBitWriter (BW bool_u32 new_ok write_bits_ok flush_ok)

/-- `w` holds the bytes `A` and no bits past them. -/
def Aligned (w : BW) (A : List UInt8) : Prop :=
  w.bits = Int32.ofNat 0 ∧ w.buf = UInt64.ofNat 0 ∧ Filled w.output (bytesOf A)

theorem Aligned.holds {w : BW} {A : List UInt8} (h : Aligned w A) : TranslatedBitWriter.Holds w (bytesBits A) :=
  ⟨bytesBits A, [], by simp, by rw [bytesBits_length]; omega, by simp, h.1, h.2.1, by
    rw [packBits_bytesBits]; exact h.2.2⟩

theorem new_aligned (F : Nat) : ∃ w, Returns F «core:deflate/core:deflate/BitWriter::new» w ∧ Aligned w [] := by
  obtain ⟨w, hy, full, rest, he, -, -, hbits, hbuf, hout⟩ := new_ok F
  obtain ⟨rfl, rfl⟩ := List.append_eq_nil_iff.mp he.symm
  rw [show packBits [] = bytesOf [] from packBits_bytesBits []] at hout
  exact ⟨w, hy, hbits, hbuf, hout⟩

/-- A stored block's 3 header bits, then `flush`: its header byte. -/
theorem header_write {β : Type} (w : BW) (A : List UInt8) (hA : Aligned w A) (hs : A.length < 2 ^ 27 + 2 ^ 16)
    (final : Bool) (F : Nat) (hF : 4 < F) (H : Mem → Prop) (k : Unit × BW → M β) (R : β → Prop)
    (hk : ∀ w', Aligned w' (A ++ [first final]) → ∃ b, R b ∧ Returns F (k ((), w')) b H) :
    ∃ b, R b ∧ Returns F («core:deflate/core:deflate/BitWriter::write_bits» w (UInt32.ofNat final.toNat)
        (Int32.ofNat 1) >>= fun y =>
      «core:deflate/core:deflate/BitWriter::write_bits» y.snd (UInt32.ofNat 0) (Int32.ofNat 2) >>= fun y =>
      «core:deflate/core:deflate/BitWriter::flush» y.snd >>= k) b H := by
  have hl := bytesBits_length A
  obtain ⟨w1, y1, h1⟩ := write_bits_ok F hF w _ hA.holds final.toNat 1
    (by cases final <;> decide) (by decide) (by omega)
  obtain ⟨w2, y2, h2⟩ := write_bits_ok F hF w1 _ h1 0 2 (by decide) (by decide)
    (by simp only [List.length_append, lsbBits_length]; omega)
  have hl2 : (bytesBits A ++ lsbBits final.toNat 1 ++ lsbBits 0 2).length = 8 * A.length + 3 := by
    simp only [List.length_append, lsbBits_length]; omega
  obtain ⟨w3, y3, hb, hu, h3⟩ := flush_ok F hF w2 _ h2 (by omega)
  rw [← packBits_pad _ 5 (by omega), show bytesBits A ++ lsbBits final.toNat 1 ++ lsbBits 0 2 ++
      List.replicate 5 false = bytesBits (A ++ [first final]) by
    rw [bytesBits_append, List.append_assoc, List.append_assoc]; congr 1; cases final <;> decide,
    packBits_bytesBits] at h3
  obtain ⟨b, hR, hy⟩ := hk w3 ⟨hb, hu, h3⟩
  exact ⟨b, hR, Returns.bind (y1.mono fun _ _ => trivial) (Returns.bind (y2.mono fun _ _ => trivial)
    (Returns.bind (y3.mono fun _ _ => trivial) hy))⟩

/-- A stored block past its header byte: LEN and NLEN, then `len` bytes of the
input from `p`. -/
theorem chunk_write {β : Type} (out : Bytes) (A : List UInt8) (hA : Filled out (bytesOf A)) (input : Bytes)
    (x : List UInt8) (hin : TranslatedLinear.Rep input (bytesOf x)) (p len : Nat) (hpl : p + len ≤ x.length)
    (hlen : len < 65536) (hs : A.length + len + 4 < 2 ^ 28) (F : Nat) (hF : 2 < F) (H : Mem → Prop)
    (k : Unit × Bytes → M β) (R : β → Prop)
    (hk : ∀ out', Filled out' (bytesOf (A ++ ([leByte len 0, leByte len 1, leByte (len ^^^ 0xFFFF) 0,
      leByte (len ^^^ 0xFFFF) 1] ++ (x.drop p).take len))) → ∃ b, R b ∧ Returns F (k ((), out')) b H) :
    ∃ b, R b ∧ Returns F («core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u16>» out
        (Wado.cast (Int32.ofNat len)) >>= fun y =>
      «core:prelude/bytes.wado/core:prelude/bytes.wado/ByteList::push_le<u16>» y.snd
        (Wado.cast (Int32.ofNat len ^^^ Int32.ofNat 65535)) >>= fun y =>
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>^core:prelude/traits.wado/Index<core:prelude/range.wado/RangeExclusive<i32>>::index»
        input { start := Int32.ofNat p, «end» := Int32.ofNat (p + len) } >>= fun s =>
      «core:prelude/list.wado/core:prelude/list.wado/List<u8>::extend_from_slice» y.snd s >>= k) b H := by
  have hxs : (bytesOf x).size = x.length := bytesOf_size x
  have hn := hin.h30
  have hA0 : (bytesOf A).size = A.length := bytesOf_size A
  have hxor : len ^^^ 65535 < 2 ^ 16 := Nat.xor_lt_two_pow (by omega) (by decide)
  obtain ⟨l2, y2, h2⟩ := push_le16_ok F hF out _ (UInt16.ofNat len) hA (by omega)
  obtain ⟨l3, y3, h3⟩ := push_le16_ok F hF l2 _ (UInt16.ofNat (len ^^^ 65535)) h2
    (by simp only [ByteArray.size_append, hA0, leBytes_size]; omega)
  let c := (x.drop p).take len
  have hc : c.length = len := by simp [c]; omega
  obtain ⟨l4, e4, h4⟩ := extend_from_slice_ok l3 _ (bytesOf c) input.repr p h3
    (by rw [bytesOf_size, hc]; have := hin.hsz; omega)
    (fun j hj => by
      rw [bytesOf_size, hc] at hj
      rw [hin.hd (p + j) (by omega), bytesOf_get, bytesOf_get]
      simp only [c, List.getElem!_eq_getElem?_getD, List.getElem?_take, List.getElem?_drop, hj, ↓reduceIte])
    (by rw [bytesOf_size, hc]; omega)
    (by simp only [ByteArray.size_append, hA0, leBytes_size, bytesOf_size, hc]; omega)
  rw [bytesOf_size, hc] at e4
  rw [UInt16.toNat_ofNat', UInt16.toNat_ofNat',
    Nat.mod_eq_of_lt (show len < 2 ^ 16 by omega), Nat.mod_eq_of_lt hxor, leBytes_two, leBytes_two,
    bytesOf_append, bytesOf_append, bytesOf_append] at h4
  obtain ⟨b, hb, hy⟩ := hk l4 (by simpa [c] using h4)
  refine ⟨b, hb, ?_⟩
  rw [cast_i32_u16 len (by omega), i32_xor len 65535 (by omega) (by omega),
    cast_i32_u16 _ hxor]
  refine Returns.bind (y2.mono fun _ _ => trivial) (Returns.bind (y3.mono fun _ _ => trivial) ?_)
  rw [range_slice input x.length p (p + len) hin.hu (by omega) hpl (by omega), pure_bind, e4, pure_bind]
  exact hy

/-- `deflate_stored` writes the input as stored blocks of at most 65535 bytes
each, the last one final. -/
theorem deflate_stored_ok (input : Bytes) (x : List UInt8) (hin : TranslatedLinear.Rep input (bytesOf x))
    (hx : x.length < 2 ^ 27) (F : Nat) (hF : x.length / 65535 + 4 < F) (H : Mem → Prop) :
    ∃ out, Returns F («core:deflate/deflate_stored» input) out H ∧ Filled out (bytesOf (storedBytes (chunks x))) := by
  have hxs : (bytesOf x).size = x.length := bytesOf_size x
  have hu := hin.hu
  rw [hxs] at hu
  obtain ⟨n, hn⟩ : ∃ n, x.length = n := ⟨_, rfl⟩
  rw [hn] at hu hx hF
  obtain ⟨w0, hy0, hw0⟩ := new_aligned F
  obtain ⟨l0, er, hl0, -⟩ := reserve_ok w0.output _ (n + (n / 65535 + 1) * 5) hw0.2.2
    (by rw [bytesOf_size]; simp only [List.length_nil]; omega)
  let I : BW × Int32 → Prop := fun s => ∃ k A, s.2 = Int32.ofNat (65535 * k) ∧ 65535 * k ≤ n ∧
    (65535 * k < n ∨ k = 0) ∧ A.length = 65540 * k ∧ Aligned s.1 A ∧
    A ++ storedBytes (chunks (x.drop (65535 * k))) = storedBytes (chunks x)
  let μ : BW × Int32 → Nat := fun s => (n - s.2.toBitVec.toNat) / 65535 + 1
  let Q : Nat × (BW × Int32) → Prop := fun r => Aligned r.2.1 (storedBytes (chunks x))
  suffices hs : ∃ out, Filled out (bytesOf (storedBytes (chunks x))) ∧
      Returns F («core:deflate/deflate_stored» input) out H by
    obtain ⟨out, h1, h2⟩ := hs
    exact ⟨out, h2, h1⟩
  simp only [«core:deflate/deflate_stored», «core:deflate/write_stored», «core:deflate/write_stored$loop_1».eq_unfold,
    «core:prelude/list.wado/core:prelude/list.wado/List<u8>::len», hu, «core:deflate/STORED_MAX», i32_lit, u32_lit,
    pure_bind, i32_div n 65535 (by omega) (by omega) (by omega), i32_add, i32_mul, bind_assoc, ↓reduceIte,
    bool_u32]
  refine bind_ex (hy0.mono fun _ _ => trivial) ?_
  rw [er, pure_bind]
  refine loop_bind_measure ({ w0 with output := l0 }, Int32.ofNat 0) _ _ I μ Q F ?_
    ⟨0, [], rfl, Nat.zero_le _, Or.inr rfl, rfl, ⟨hw0.1, hw0.2.1, hl0⟩, by simp⟩
    (by show (n - (Int32.ofNat 0).toBitVec.toNat) / 65535 + 1 < F; rw [toNat_ofNat 0 (by omega)]; omega) _ ?_
  · rintro ⟨w, pos⟩ ⟨k, A, hpos, hkn, hk0, hAl, hA, hAe⟩
    simp only at hpos hA; subst hpos
    have hdrop : (x.drop (65535 * k)).length = n - 65535 * k := by simp [hn]
    simp only [i32_sub n (65535 * k) hkn, i32_min (n - 65535 * k) 65535 (by omega) (by omega), pure_bind, i32_add,
      ge_iff_le]
    by_cases hlast : n - 65535 * k ≤ 65535
    · rw [Nat.min_eq_left hlast]
      simp only [i32_le n (65535 * k + (n - 65535 * k)) (by omega) (by omega),
        show n ≤ 65535 * k + (n - 65535 * k) by omega, decide_true, ↓reduceIte]
      refine header_write w A hA (by omega) true F (by omega) H _ _ fun w' hw' => ?_
      refine chunk_write w'.output _ hw'.2.2 input x hin (65535 * k) (n - 65535 * k) (by omega) (by omega)
        (by rw [List.length_append, List.length_singleton]; omega) F (by omega) H _ _ fun out' hout =>
          ⟨_, Or.inr ⟨0, _, rfl, hw'.1, hw'.2.1, ?_⟩, Returns.pure _ _ _⟩
      have hc : chunks (x.drop (65535 * k)) = [x.drop (65535 * k)] := by rw [chunks]; simp only [hdrop, hlast, ↓reduceIte]
      rw [hc] at hAe
      show Filled out' (bytesOf (storedBytes (chunks x)))
      rw [← hAe]
      rw [List.take_of_length_le (by omega)] at hout
      simpa [storedBytes, hdr, first, hdrop] using hout
    · rw [Nat.min_eq_right (by omega)]
      simp only [i32_le n (65535 * k + 65535) (by omega) (by omega),
        show ¬ n ≤ 65535 * k + 65535 by omega, decide_false, Bool.false_eq_true, ↓reduceIte]
      refine header_write w A hA (by omega) false F (by omega) H _ _ fun w' hw' => ?_
      refine chunk_write w'.output _ hw'.2.2 input x hin (65535 * k) 65535 (by omega) (by omega)
        (by rw [List.length_append, List.length_singleton]; omega) F (by omega) H _ _ fun out' hout =>
          ⟨_, Or.inl ⟨_, rfl, ?_, ?_⟩, Returns.pure _ _ _⟩
      · have hc : chunks (x.drop (65535 * k)) =
            (x.drop (65535 * k)).take 65535 :: chunks ((x.drop (65535 * k)).drop 65535) := by
          rw [chunks]; simp only [hdrop, show ¬ n - 65535 * k ≤ 65535 by omega, ↓reduceIte]
        rw [hc, storedBytes_cons _ _ (chunks_ne _), List.drop_drop] at hAe
        refine ⟨k + 1, _, ?_, by omega, by omega, ?_, ⟨hw'.1, hw'.2.1, hout⟩, ?_⟩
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
  · rintro ⟨e, w, pos⟩ hq
    exact ⟨w.output, hq.2.2, Returns.pure _ _ _⟩

end TranslatedStored
