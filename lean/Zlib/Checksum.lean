/-!
# Adler-32 (RFC 1950) and CRC-32 (RFC 1952)

Adler-32 is the definition RFC 1950 section 2.2 gives under ADLER32, with the
sample code of its section 9. RFC 1952 defines CRC-32 by reference to ISO 3309
and ITU-T V.42, and section 8 gives sample code: the reflected polynomial
`0xedb88320`, preset and inverted with all ones.

Each is first its definition, one byte (for CRC-32, one bit) at a time. The
oracle runs a faster CRC-32, a byte at a time through a table, and
`crc32_eq_spec` proves the two equal.
-/

namespace Zlib

def adlerBase : Nat := 65521

/-- `s1` is one plus the sum of the bytes, `s2` the sum of every `s1` along
the way, both modulo 65521; the checksum is `s2 * 65536 + s1`. -/
def adler32 (data : ByteArray) : UInt32 :=
  let (s1, s2) := data.foldl (init := ((1 : Nat), (0 : Nat))) fun (s1, s2) b =>
    let s1 := (s1 + b.toNat) % adlerBase
    (s1, (s2 + s1) % adlerBase)
  (s2 * 65536 + s1).toUInt32

/-- One bit of the reflected CRC with polynomial 0xEDB88320. -/
def crcBit (c : UInt32) : UInt32 :=
  if c &&& 1 == 1 then (0xEDB88320 : UInt32) ^^^ (c >>> 1) else c >>> 1

def crcBit8 (c : UInt32) : UInt32 :=
  crcBit (crcBit (crcBit (crcBit (crcBit (crcBit (crcBit (crcBit c)))))))

def crcByteSpec (c : UInt32) (b : UInt8) : UInt32 := crcBit8 (c ^^^ b.toUInt32)

/-- The CRC preset and inverted with all ones, one bit at a time. -/
def crc32Spec (data : ByteArray) : UInt32 :=
  data.foldl (init := (0xFFFFFFFF : UInt32)) crcByteSpec ^^^ 0xFFFFFFFF

/-- `f` at `0` to `n - 1`. A table is stated through this, for an `n` that is a
variable, because a proof that sees `Array.ofFn` at a literal size tries to
evaluate it. -/
def tabulate (f : Nat → UInt32) (n : Nat) : Array UInt32 := Array.ofFn (n := n) fun i => f i.val

theorem tabulate_getElem! (f : Nat → UInt32) (n i : Nat) (h : i < n) :
    (tabulate f n)[i]! = f i := by
  rw [getElem!_pos (tabulate f n) i (by simp [tabulate, h])]
  simp [tabulate]

def crcTable : Array UInt32 := tabulate (fun i => crcBit8 i.toUInt32) 256

def crcByte (c : UInt32) : UInt8 → UInt32 := fun b =>
  crcTable[((c ^^^ b.toUInt32) &&& 0xFF).toNat]! ^^^ (c >>> 8)

def crc32 (data : ByteArray) : UInt32 :=
  data.foldl (init := (0xFFFFFFFF : UInt32)) crcByte ^^^ 0xFFFFFFFF

theorem and_one_cases (c : UInt32) : c &&& 1 = 0 ∨ c &&& 1 = 1 := by
  have h : (c &&& 1).toNat = c.toNat % 2 := by
    rw [UInt32.toNat_and, show (1 : UInt32).toNat = 1 from rfl, Nat.and_one_is_mod]
  rcases Nat.mod_two_eq_zero_or_one c.toNat with e | e
  · left; apply UInt32.toNat_inj.mp; rw [h, e]; rfl
  · right; apply UInt32.toNat_inj.mp; rw [h, e]; rfl

/-- Proves an equation between XORs of the same words in another order. -/
macro "xor_ac" : tactic => `(tactic| (
  apply UInt32.toBitVec_inj.mp
  simp only [UInt32.toBitVec_xor]
  ext i hi
  simp only [BitVec.getElem_xor]
  simp [Bool.xor_comm, Bool.xor_left_comm]))

/-- A bit step is linear over XOR. -/
theorem crcBit_xor (a b : UInt32) : crcBit (a ^^^ b) = crcBit a ^^^ crcBit b := by
  have hab : (a ^^^ b) &&& 1 = (a &&& 1) ^^^ (b &&& 1) := by
    apply UInt32.toBitVec_inj.mp
    simp only [UInt32.toBitVec_and, UInt32.toBitVec_xor]
    ext i hi
    simp only [BitVec.getElem_and, BitVec.getElem_xor]
    cases a.toBitVec[i] <;> cases b.toBitVec[i] <;> simp
  rcases and_one_cases a with ha | ha <;> rcases and_one_cases b with hb | hb <;>
    simp_all [crcBit, UInt32.shiftRight_xor] <;> xor_ac

theorem crcBit8_xor (a b : UInt32) : crcBit8 (a ^^^ b) = crcBit8 a ^^^ crcBit8 b := by
  simp only [crcBit8, crcBit_xor]

theorem crcBit_even (c : UInt32) (h : c &&& 1 = 0) : crcBit c = c >>> 1 := by
  simp [crcBit, h]

/-- Proves an equation of shifts and masks of one word bit by bit. -/
macro "shifts_ext" : tactic => `(tactic| (
  apply UInt32.toBitVec_inj.mp
  simp only [UInt32.toBitVec_and, UInt32.toBitVec_shiftRight, UInt32.toBitVec_shiftLeft]
  ext i hi
  simp
  try (intro h; have := BitVec.lt_of_getLsbD h; omega)
  try omega))

theorem low8 (i : Nat) (h : i < 32) : (255#32)[i] = decide (i < 8) := by
  rw [← BitVec.getLsbD_eq_getElem]; revert i; decide

/-- The eight steps of a word whose low byte is zero shift it. -/
theorem crcBit8_high (x : UInt32) : crcBit8 ((x >>> 8) <<< 8) = x >>> 8 := by
  simp (disch := shifts_ext) only [crcBit8, crcBit_even]
  shifts_ext

/-- The eight steps of a byte split into those of its low byte, which the table
holds, and a shift of the rest. -/
theorem crcBit8_split (x : UInt32) : crcBit8 x = crcBit8 (x &&& 0xFF) ^^^ (x >>> 8) := by
  have parts : x = (x &&& (0xFF : UInt32)) ^^^ ((x >>> 8) <<< 8) := by
    apply UInt32.toBitVec_inj.mp
    simp only [UInt32.toBitVec_xor, UInt32.toBitVec_and, UInt32.toBitVec_shiftRight,
      UInt32.toBitVec_shiftLeft, UInt32.toBitVec_ofNat]
    ext i hi
    by_cases h : i < 8
    · simp [h, low8 i hi]
    · simp [h, low8 i hi, show 8 + (i - 8) = i by omega, BitVec.getLsbD_eq_getElem hi]
  conv => lhs; rw [parts]
  rw [crcBit8_xor, crcBit8_high]

theorem crcByte_eq_spec (c : UInt32) (b : UInt8) : crcByte c b = crcByteSpec c b := by
  have hidx : ((c ^^^ b.toUInt32) &&& 0xFF).toNat < 256 := by
    rw [UInt32.toNat_and]; exact Nat.lt_of_le_of_lt Nat.and_le_right (by decide)
  have hlow : (c ^^^ b.toUInt32) >>> 8 = c >>> 8 := by
    have : b.toUInt32 >>> 8 = 0 := by
      apply UInt32.toNat_inj.mp
      rw [UInt32.toNat_shiftRight, UInt8.toNat_toUInt32, show (8 : UInt32).toNat % 32 = 8 from rfl,
        Nat.shiftRight_eq_div_pow]
      have := b.toNat_lt
      simp only [UInt32.toNat_zero]
      omega
    rw [UInt32.shiftRight_xor, this, UInt32.xor_zero]
  have hround : ∀ x : UInt32, x.toNat.toUInt32 = x := fun _ => UInt32.ofNat_toNat
  rw [crcByte, crcTable, tabulate_getElem! _ _ _ hidx, hround, ← hlow, ← crcBit8_split]
  rfl

theorem crc32_eq_spec (data : ByteArray) : crc32 data = crc32Spec data := by
  have : crcByte = crcByteSpec := by funext c b; exact crcByte_eq_spec c b
  simp [crc32, crc32Spec, this]

/-- info: 'Zlib.crc32_eq_spec' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms crc32_eq_spec

/-- info: 'Zlib.crcBit8_split' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms crcBit8_split

/-- info: 'Zlib.crcBit_xor' depends on axioms: [propext, Classical.choice, Quot.sound] -/
#guard_msgs in #print axioms crcBit_xor

/-! Known answers. The proofs tie the translations to these definitions, so a
definition that misreads its RFC would pass them all; these do not. Each value
is zlib's, run as a black box. `0xCBF43926` is also the check value the CRC
catalogue publishes for CRC-32/ISO-HDLC, the CRC RFC 1952 cites. 5553 bytes of
`0xFF` carry both of Adler-32's sums past 65521. -/

#guard adler32 ByteArray.empty == 0x00000001
#guard adler32 "Wikipedia".toUTF8 == 0x11E60398
#guard adler32 ⟨.replicate 5553 0xFF⟩ == 0x8E299C8B
#guard crc32Spec ByteArray.empty == 0
#guard crc32Spec "123456789".toUTF8 == 0xCBF43926

end Zlib
