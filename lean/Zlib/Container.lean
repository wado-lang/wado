import Zlib.Inflate
import Zlib.Checksum

/-!
# The zlib (RFC 1950) and gzip (RFC 1952) containers

The texts are `wado-compiler/ref/rfc1950.txt` and `rfc1952.txt`. `decode`
reads one stream and hands back the bytes after it, which RFC 1950 section 2.2
says "are not part of the zlib stream". `decompress` reads the whole input:
for gzip every member of it, since a file is members "with no additional
information before, between, or after them" (RFC 1952 section 2.2), and it
refuses anything left over.
-/

namespace Zlib

inductive Format where
  | raw
  | zlib
  | gzip
  deriving Repr, BEq, DecidableEq, Inhabited

def byteAt (input : ByteArray) (i : Nat) (what : String) : Except Error Nat :=
  if h : i < input.size then .ok (input[i]'h).toNat else .error (.header what)

/-- RFC 1950 stores multi-byte numbers "with the MOST-significant byte first". -/
def u32be (input : ByteArray) (i : Nat) : Except Error UInt32 := do
  let mut v := 0
  for k in [0:4] do
    v := v * 256 + (← byteAt input (i + k) "truncated trailer")
  return v.toUInt32

/-- RFC 1952 stores them "with the least-significant byte first". -/
def u32le (input : ByteArray) (i : Nat) : Except Error UInt32 := do
  let mut v := 0
  for k in [0:4] do
    v := v + (← byteAt input (i + k) "truncated trailer") * 256 ^ k
  return v.toUInt32

/-- A raw DEFLATE stream at `start`: its output and the index of the byte after
its final block. -/
def rawAt (input : ByteArray) (start : Nat) (window : Nat := 32768) : Except Error (ByteArray × Nat) := do
  let (out, endBit) ← inflateAt input start window
  return (out, (endBit + 7) / 8)

/-- RFC 1950 section 2.2, checked as section 2.3 requires: "A compliant
decompressor must check CMF, FLG, and ADLER32". -/
def zlibAt (input : ByteArray) (start : Nat) : Except Error (ByteArray × Nat) := do
  let cmf ← byteAt input start "truncated header"
  let flg ← byteAt input (start + 1) "truncated header"
  -- "only the value 8 is permitted in this version"
  if cmf % 16 != 8 then throw (.header "compression method")
  -- "Values of CINFO above 7 are not allowed in this version of the
  -- specification."
  let cinfo := cmf / 16
  if cinfo > 7 then throw (.header "window size")
  -- CMF and FLG, "viewed as a 16-bit unsigned integer stored in MSB order
  -- (CMF*256 + FLG), is a multiple of 31".
  if (cmf * 256 + flg) % 31 != 0 then throw (.header "check bits")
  -- Without a format around it that names preset dictionaries, "a compliant
  -- decompressor must reject any stream in which the FDICT flag is set".
  if flg &&& 0x20 != 0 then throw (.header "preset dictionary")
  -- "CINFO is the base-2 logarithm of the LZ77 window size, minus eight".
  let (out, trailer) ← rawAt input (start + 2) (2 ^ (cinfo + 8))
  -- ADLER32 is "a checksum value of the uncompressed data".
  if (← u32be input trailer) != adler32 out then throw .checksumMismatch
  return (out, trailer + 4)

/-- Index just past the zero byte that ends the string at `i`. -/
def skipZeroTerminated (input : ByteArray) (i : Nat) : Except Error Nat :=
  go i (input.size - i + 1)
where
  go (i : Nat) : Nat → Except Error Nat
    | 0 => .error (.header "unterminated string")
    | fuel + 1 => do
      if (← byteAt input i "unterminated string") == 0 then return i + 1
      go (i + 1) fuel

/-- Where the header of the member at `start` ends (RFC 1952 section 2.3), read
as section 2.3.1.2 requires: "A compliant decompressor must check ID1, ID2, and
CM", "must examine FEXTRA/XLEN, FNAME, FCOMMENT and FHCRC at least so it can
skip over the optional fields", and "must give an error indication if any
reserved bit is non-zero". It "need not examine any other part of the header or
trailer"; what this decoder does with the rest is listed in `lean/README.md`. -/
def gzipHeaderEnd (input : ByteArray) (start : Nat) : Except Error Nat := do
  -- "ID1 = 31 (0x1f, \037), ID2 = 139 (0x8b, \213)"
  if (← byteAt input start "truncated header") != 31 then throw (.header "magic")
  if (← byteAt input (start + 1) "truncated header") != 139 then throw (.header "magic")
  -- "CM = 0-7 are reserved. CM = 8 denotes the "deflate" compression method"
  if (← byteAt input (start + 2) "truncated header") != 8 then throw (.header "compression method")
  let flg ← byteAt input (start + 3) "truncated header"
  -- Bits 5 to 7 are reserved.
  if flg &&& 0xE0 != 0 then throw (.header "reserved flags")
  -- MTIME, XFL and OS take the six bytes after FLG.
  let mut i := start + 10
  -- FEXTRA: XLEN, two bytes, then XLEN bytes, skipped whole.
  if flg &&& 0x04 != 0 then
    let xlen := (← byteAt input i "extra field") + (← byteAt input (i + 1) "extra field") * 256
    i := i + 2 + xlen
  -- FNAME, then FCOMMENT: each "terminated by a zero byte".
  if flg &&& 0x08 != 0 then i ← skipZeroTerminated input i
  if flg &&& 0x10 != 0 then i ← skipZeroTerminated input i
  -- FHCRC: the CRC16, skipped.
  if flg &&& 0x02 != 0 then i := i + 2
  return i

/-- One member at `start`: its header, its compressed blocks, then their CRC-32
and size. -/
def gzipAt (input : ByteArray) (start : Nat) : Except Error (ByteArray × Nat) := do
  let i ← gzipHeaderEnd input start
  if i > input.size then throw (.header "header extends past the end")
  let (out, trailer) ← rawAt input i
  -- CRC32 "of the uncompressed data", then ISIZE, "the size of the original
  -- (uncompressed) input data modulo 2^32".
  if (← u32le input trailer) != crc32 out then throw .checksumMismatch
  if (← u32le input (trailer + 4)) != out.size.toUInt32 then throw .sizeMismatch
  return (out, trailer + 8)

def decodeAt : Format → ByteArray → Nat → Except Error (ByteArray × Nat)
  | .raw => (rawAt · ·)
  | .zlib => zlibAt
  | .gzip => gzipAt

/-- One stream at the start of `input`: its output and the bytes after it. -/
def decode (format : Format) (input : ByteArray) : Except Error (ByteArray × ByteArray) := do
  let (out, next) ← decodeAt format input 0
  return (out, input.extract next input.size)

def startsGzipMember (input : ByteArray) (i : Nat) : Bool :=
  i + 1 < input.size && input.get! i == 31 && input.get! (i + 1) == 139

/-- The whole input as one stream, or for gzip as a series of members, their
outputs concatenated. -/
def decompress (format : Format) (input : ByteArray) : Except Error ByteArray := do
  let (out, next) ← decodeAt format input 0
  let (out, next) ← if format == .gzip then members out next input.size else pure (out, next)
  if next != input.size then throw .trailingData
  return out
where
  members (out : ByteArray) (i : Nat) : Nat → Except Error (ByteArray × Nat)
    | 0 => .ok (out, i)
    | fuel + 1 =>
      if startsGzipMember input i then do
        let (more, next) ← gzipAt input i
        members (out ++ more) next fuel
      else .ok (out, i)

end Zlib
