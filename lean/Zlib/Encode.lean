import Zlib.Canonical

/-!
# Writing what the decoder reads (RFC 1951, sections 3.1.1 and 3.2.2)

An encoder writes bits, and `packBits` packs them into bytes as section 3.1.1
says the decoder reads them. `code_fits` proves that lengths `Huffman.check`
accepts give each symbol a code that fits in its length, and `decode_written`
that the code `codeBits` writes, wherever it sits among other bits,
`Huffman.decode` reads back as the symbol.
-/

namespace Zlib.Encode

open Canonical

variable {w : Nat}

/-! ## Packing bits into bytes -/

/-- The number whose bits, least significant first, are `bs`. -/
def bitsVal : List Bool → Nat
  | [] => 0
  | b :: bs => b.toNat + 2 * bitsVal bs

/-- "Data elements are packed into bytes in order of increasing bit number
within the byte, i.e., starting with the least-significant bit of the byte."
The last byte is padded with zero bits. -/
def packBits (bs : List Bool) : ByteArray :=
  ⟨((List.range ((bs.length + 7) / 8)).map fun k => (bitsVal ((bs.drop (8 * k)).take 8)).toUInt8).toArray⟩

theorem bitsVal_lt : ∀ bs : List Bool, bitsVal bs < 2 ^ bs.length
  | [] => by simp [bitsVal]
  | b :: bs => by
    have := bitsVal_lt bs
    have : b.toNat ≤ 1 := by cases b <;> simp
    simp only [bitsVal, List.length_cons, Nat.pow_succ]
    omega

theorem bitsVal_bit : ∀ (bs : List Bool) (r : Nat), bitsVal bs / 2 ^ r % 2 = (bs[r]?.getD false).toNat
  | [], r => by simp [bitsVal]
  | b :: bs, 0 => by cases b <;> simp [bitsVal] <;> omega
  | b :: bs, r + 1 => by
    have : b.toNat ≤ 1 := by cases b <;> simp
    rw [Nat.pow_succ, Nat.mul_comm, ← Nat.div_div_eq_div_mul,
      show (bitsVal (b :: bs)) / 2 = bitsVal bs by simp only [bitsVal]; omega]
    simpa using bitsVal_bit bs r

theorem bitsVal_append (a b : List Bool) : bitsVal (a ++ b) = bitsVal a + 2 ^ a.length * bitsVal b := by
  induction a with
  | nil => simp [bitsVal]
  | cons x a ih =>
    simp only [List.cons_append, bitsVal, ih, List.length_cons, Nat.pow_succ, Nat.mul_add, Nat.add_assoc,
      Nat.mul_comm (2 ^ a.length) 2, Nat.mul_assoc]

theorem bitsVal_split (bs : List Bool) (m : Nat) (hm : m ≤ bs.length) :
    bitsVal bs = bitsVal (bs.take m) + 2 ^ m * bitsVal (bs.drop m) := by
  conv => lhs; rw [← List.take_append_drop m bs]
  rw [bitsVal_append, List.length_take, Nat.min_eq_left hm]

theorem bitsVal_take (bs : List Bool) (m : Nat) (hm : m ≤ bs.length) :
    bitsVal (bs.take m) = bitsVal bs % 2 ^ m := by
  have := bitsVal_lt (bs.take m)
  rw [List.length_take, Nat.min_eq_left hm] at this
  rw [bitsVal_split bs m hm, Nat.add_mul_mod_self_left, Nat.mod_eq_of_lt this]

theorem bitsVal_drop (bs : List Bool) (m : Nat) (hm : m ≤ bs.length) :
    bitsVal (bs.drop m) = bitsVal bs / 2 ^ m := by
  have := bitsVal_lt (bs.take m)
  rw [List.length_take, Nat.min_eq_left hm] at this
  rw [bitsVal_split bs m hm, Nat.add_mul_div_left _ _ (Nat.two_pow_pos m), Nat.div_eq_of_lt this, Nat.zero_add]

theorem packBits_size (bs : List Bool) : (packBits bs).size = (bs.length + 7) / 8 := by
  simp [packBits, ByteArray.size]

theorem packBits_getElem (bs : List Bool) (k : Nat) (hk : k < (packBits bs).size) :
    (packBits bs)[k] = (bitsVal ((bs.drop (8 * k)).take 8)).toUInt8 := by
  simp [packBits, ByteArray.getElem_eq_getElem_data]

/-- Byte `k` of `bs` packed is bits `8 k` to `8 k + 8` of its value. -/
theorem packBits_get_val (bs : List Bool) (k : Nat) (hk : k < (packBits bs).size) (h8 : 8 * k + 8 ≤ bs.length) :
    (packBits bs)[k] = UInt8.ofNat (bitsVal bs / 2 ^ (8 * k) % 2 ^ 8) := by
  rw [packBits_getElem, bitsVal_take _ 8 (by simp; omega), bitsVal_drop _ _ (by omega)]

/-- Bits short of a byte, packed, are one byte of their value. -/
theorem packBits_one (y : List Bool) (h0 : 0 < y.length) (h8 : y.length ≤ 8) :
    packBits y = ⟨#[UInt8.ofNat (bitsVal y)]⟩ := by
  apply ByteArray.ext_getElem (by rw [packBits_size]; show _ = 1; omega)
  intro k hk _
  rw [packBits_size] at hk
  obtain rfl : k = 0 := by omega
  rw [packBits_getElem, List.drop_zero, List.take_of_length_le (by omega), Nat.toUInt8_eq]
  rfl

/-- Each bit reads back where it was written, and past the end a zero. -/
theorem bitAt_packBits (bs : List Bool) (i : Nat) : bitAt (packBits bs) i = (bs[i]?.getD false).toNat := by
  unfold bitAt
  rw [Zlib.get!_eq]
  by_cases h : i / 8 < (packBits bs).size
  · rw [getElem!_pos (packBits bs) (i / 8) h]
    have hlt := bitsVal_lt ((bs.drop (8 * (i / 8))).take 8)
    have h8 : ((bs.drop (8 * (i / 8))).take 8).length ≤ 8 := by simp; omega
    have h256 : bitsVal ((bs.drop (8 * (i / 8))).take 8) < 256 :=
      Nat.lt_of_lt_of_le hlt (Nat.pow_le_pow_right (by omega) h8)
    simp only [packBits, ByteArray.getElem_eq_getElem_data, List.getElem_toArray, List.getElem_map,
      List.getElem_range, Nat.toUInt8_eq, UInt8.toNat_ofNat', Nat.shiftRight_eq_div_pow]
    rw [Nat.mod_eq_of_lt h256, bitsVal_bit, List.getElem?_take_of_lt (by omega), List.getElem?_drop,
      show 8 * (i / 8) + i % 8 = i by omega]
  · rw [getElem!_neg (packBits bs) (i / 8) h]
    rw [packBits_size] at h
    rw [List.getElem?_eq_none (by omega)]
    have : (default : UInt8).toNat = 0 := rfl
    simp [this]

/-! ## A code's bits -/

/-- The low `n` bits of `c`, most significant first: "Huffman codes are packed
starting with the most-significant bit of the code." -/
def msbBits (c : Nat) : Nat → List Bool
  | 0 => []
  | n + 1 => msbBits (c / 2) n ++ [c % 2 == 1]

theorem msbBits_length (c n : Nat) : (msbBits c n).length = n := by
  induction n generalizing c with
  | zero => rfl
  | succ n ih => simp [msbBits, ih]

/-- The value of a code written most significant bit first, one more bit at a time. -/
theorem msbBits_succ (i : Nat) : ∀ c, bitsVal (msbBits c (i + 1)) = 2 * bitsVal (msbBits c i) + c / 2 ^ i % 2 := by
  induction i with
  | zero =>
    intro c
    simp only [msbBits, List.nil_append, bitsVal, Nat.pow_zero, Nat.div_one]
    rcases Nat.mod_two_eq_zero_or_one c with h | h <;> simp [h]
  | succ i ih =>
    intro c
    rw [show msbBits c (i + 1 + 1) = msbBits (c / 2) (i + 1) ++ [c % 2 == 1] from rfl,
      show msbBits c (i + 1) = msbBits (c / 2) i ++ [c % 2 == 1] from rfl, bitsVal_append, bitsVal_append,
      ih (c / 2), msbBits_length, msbBits_length, Nat.div_div_eq_div_mul, ← Nat.pow_succ', Nat.pow_succ,
      Nat.mul_comm (2 ^ i) 2, Nat.mul_assoc]
    omega

/-- Read back most significant bit first, the bits are the number's low `n`. -/
theorem readMsb_msbBits (n : Nat) :
    ∀ (c : Nat) (pre post : List Bool),
      readMsb (packBits (pre ++ msbBits c n ++ post)) pre.length n = c % 2 ^ n := by
  induction n with
  | zero => intro c pre post; simp [readMsb, Nat.mod_one]
  | succ n ih =>
    intro c pre post
    have e : pre ++ msbBits c (n + 1) ++ post = pre ++ msbBits (c / 2) n ++ ((c % 2 == 1) :: post) := by
      simp only [msbBits, List.append_assoc, List.singleton_append]
    have hb : (pre ++ msbBits (c / 2) n ++ ((c % 2 == 1) :: post))[pre.length + n]? = some (c % 2 == 1) := by
      rw [List.getElem?_append_right (by simp [msbBits_length])]
      simp [msbBits_length]
    rw [← readMsb_succ, e, ih, bitAt_packBits, hb, Option.getD_some]
    have hm := Nat.mod_mul (x := c) (a := 2) (b := 2 ^ n)
    rw [Nat.pow_succ, Nat.mul_comm (2 ^ n), hm]
    have hbit : (c % 2 == 1).toNat = c % 2 := by
      rcases Nat.mod_two_eq_zero_or_one c with h | h <;> simp [h]
    omega

/-! ## Checked lengths give codes that fit -/

/-- Lengths `Huffman.check` accepts ask for no more codes than there are. -/
theorem check_left (h : Huffman) (d : Bool) (env : Env) (st st' : State)
    (hok : h.check d env st = .ok ((), st')) : 0 ≤ h.left := by
  by_cases hlt : h.left < 0
  · simp [Huffman.check, hlt, throw, throwThe, MonadExceptOf.throw, liftM, monadLift, MonadLift.monadLift,
      StateT.lift, bind, ReaderT.bind, StateT.bind, Except.bind] at hok
  · omega

/-- Lengths that ask for no more codes than there are, as `Huffman.check`
requires (`check_left`), give each symbol whose length is from 1 to `maxBits` a
code that fits in its length. -/
theorem code_fits (lengths : Array Nat) (hleft : 0 ≤ (Huffman.ofLengths lengths).left)
    (s : Nat) (hs : s < lengths.size) (hL1 : 1 ≤ lengths[s]!) (hL : lengths[s]! ≤ maxBits) :
    code lengths s < 2 ^ lengths[s]! := by
  generalize hLdef : lengths[s]! = L at *
  rw [Huffman.left, left_foldl _ (blCount lengths) (fun l _ hl => count_ofLengths lengths l hl) maxBits
    (Nat.le_refl _)] at hleft
  have hlft : 0 ≤ lft (blCount lengths) L := by
    by_cases hneg : lft (blCount lengths) L < 0
    · have := lft_neg _ L hneg (maxBits - L)
      rw [show L + (maxBits - L) = maxBits by omega] at this
      omega
    · omega
  rw [lft_blCount lengths _ (fun _ _ => rfl)] at hlft
  obtain ⟨hrank, -⟩ := withLength_rank lengths s L hs hLdef
  have hcode : code lengths s = nextCode lengths L + ((List.range s).filter (lengths[·]! == L)).length := by
    simp [code, hLdef]
  have hcount : blCount lengths L = (withLength lengths L).length := by simp [blCount]; omega
  have : ((2 ^ L : Nat) : Int) = (2 : Int) ^ L := by simp
  simp only [nextCode] at hcode
  omega

/-! ## Written codes read back -/

/-- The bits of `s`'s code, as section 3.2.2 assigns it. -/
def codeBits (lengths : Array Nat) (s : Nat) : List Bool := msbBits (code lengths s) lengths[s]!

/-- Wherever `s`'s code is written among other bits, `Huffman.decode` reads `s`
there and consumes exactly the code. -/
theorem decode_written (lengths : Array Nat) (hleft : 0 ≤ (Huffman.ofLengths lengths).left)
    (s : Nat) (hs : s < lengths.size) (hL1 : 1 ≤ lengths[s]!) (hL : lengths[s]! ≤ maxBits)
    (pre post : List Bool) (out : ByteArray) :
    (Huffman.ofLengths lengths).decode ⟨packBits (pre ++ codeBits lengths s ++ post), w⟩ ⟨pre.length, out⟩ =
      .ok (s, ⟨pre.length + lengths[s]!, out⟩) := by
  apply decode_canonical lengths s hs hL1 hL
  · rw [packBits_size]
    simp only [codeBits, List.length_append, msbBits_length]
    omega
  · rw [codeBits, readMsb_msbBits, Nat.mod_eq_of_lt (code_fits lengths hleft s hs hL1 hL)]

/-- info: 'Zlib.Encode.code_fits' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms code_fits

/-- info: 'Zlib.Encode.decode_written' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms decode_written

end Zlib.Encode
