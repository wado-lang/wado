/-!
# Adler-32 (RFC 1950, section 8) and CRC-32 (RFC 1952, section 8)

Each is its definition, one byte at a time.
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

/-- The reflected CRC with polynomial 0xEDB88320, preset and inverted with
all ones, one bit at a time. -/
def crc32 (data : ByteArray) : UInt32 :=
  let step (c : UInt32) : UInt32 :=
    if c &&& 1 == 1 then (0xEDB88320 : UInt32) ^^^ (c >>> 1) else c >>> 1
  let crc := data.foldl (init := (0xFFFFFFFF : UInt32)) fun (c : UInt32) (b : UInt8) =>
    (List.range 8).foldl (init := c ^^^ b.toUInt32) fun c _ => step c
  crc ^^^ 0xFFFFFFFF

end Zlib
