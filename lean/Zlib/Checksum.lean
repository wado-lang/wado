import Std.Tactic.BVDecide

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

/-- Each bit step is linear over XOR, so the eight steps of a byte split into
those of its low byte, which the table holds, and a shift of the rest. -/
theorem crcBit8_split (x : UInt32) : crcBit8 x = crcBit8 (x &&& 0xFF) ^^^ (x >>> 8) := by
  simp only [crcBit8, crcBit]
  bv_decide

theorem crcByte_eq_spec (c : UInt32) (b : UInt8) : crcByte c b = crcByteSpec c b := by
  have hidx : ((c ^^^ b.toUInt32) &&& 0xFF).toNat < 256 := by
    have : (c ^^^ b.toUInt32) &&& 0xFF < 256 := by bv_decide
    simpa [UInt32.lt_iff_toNat_lt] using this
  have hlow : (c ^^^ b.toUInt32) >>> 8 = c >>> 8 := by bv_decide
  have hround : ∀ x : UInt32, x.toNat.toUInt32 = x := fun _ => UInt32.ofNat_toNat
  rw [crcByte, crcTable, tabulate_getElem! _ _ _ hidx, hround, ← hlow, ← crcBit8_split]
  rfl

theorem crc32_eq_spec (data : ByteArray) : crc32 data = crc32Spec data := by
  have : crcByte = crcByteSpec := by funext c b; exact crcByte_eq_spec c b
  simp [crc32, crc32Spec, this]

end Zlib
