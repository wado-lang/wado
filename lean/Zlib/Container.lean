import Zlib.Inflate
import Zlib.Checksum

/-!
# The zlib (RFC 1950) and gzip (RFC 1952) containers

`decode` reads one stream and hands back the bytes after it; `decompress`
reads the whole input, every gzip member of it, and refuses anything left over.
-/

namespace Zlib

inductive Format where
  | raw
  | zlib
  | gzip
  deriving Repr, BEq, DecidableEq, Inhabited

def byteAt (input : ByteArray) (i : Nat) (what : String) : Except Error Nat :=
  if h : i < input.size then .ok (input[i]'h).toNat else .error (.header what)

def u32be (input : ByteArray) (i : Nat) : Except Error UInt32 := do
  let mut v := 0
  for k in [0:4] do
    v := v * 256 + (← byteAt input (i + k) "truncated trailer")
  return v.toUInt32

def u32le (input : ByteArray) (i : Nat) : Except Error UInt32 := do
  let mut v := 0
  for k in [0:4] do
    v := v + (← byteAt input (i + k) "truncated trailer") * 256 ^ k
  return v.toUInt32

/-- A raw DEFLATE stream at `start`: its output and the index of the byte after
its final block. -/
def rawAt (input : ByteArray) (start : Nat) : Except Error (ByteArray × Nat) := do
  let (out, endBit) ← inflateAt input start
  return (out, (endBit + 7) / 8)

/-- RFC 1950, section 2.2. A preset dictionary is refused: the stream cannot
be decoded without one. -/
def zlibAt (input : ByteArray) (start : Nat) : Except Error (ByteArray × Nat) := do
  let cmf ← byteAt input start "truncated header"
  let flg ← byteAt input (start + 1) "truncated header"
  if cmf % 16 != 8 then throw (.header "compression method")
  if cmf / 16 > 7 then throw (.header "window size")
  if (cmf * 256 + flg) % 31 != 0 then throw (.header "check bits")
  if flg &&& 0x20 != 0 then throw (.header "preset dictionary")
  let (out, trailer) ← rawAt input (start + 2)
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

/-- One member at `start` (RFC 1952, section 2.3). The header CRC, when
present, is skipped rather than checked, which section 2.3.1.2 permits. -/
def gzipAt (input : ByteArray) (start : Nat) : Except Error (ByteArray × Nat) := do
  if (← byteAt input start "truncated header") != 31 then throw (.header "magic")
  if (← byteAt input (start + 1) "truncated header") != 139 then throw (.header "magic")
  if (← byteAt input (start + 2) "truncated header") != 8 then throw (.header "compression method")
  let flg ← byteAt input (start + 3) "truncated header"
  if flg &&& 0xE0 != 0 then throw (.header "reserved flags")
  let mut i := start + 10
  if flg &&& 0x04 != 0 then
    let xlen := (← byteAt input i "extra field") + (← byteAt input (i + 1) "extra field") * 256
    i := i + 2 + xlen
  if flg &&& 0x08 != 0 then i ← skipZeroTerminated input i
  if flg &&& 0x10 != 0 then i ← skipZeroTerminated input i
  if flg &&& 0x02 != 0 then i := i + 2
  if i > input.size then throw (.header "header extends past the end")
  let (out, trailer) ← rawAt input i
  if (← u32le input trailer) != crc32 out then throw .checksumMismatch
  if (← u32le input (trailer + 4)) != out.size.toUInt32 then throw .sizeMismatch
  return (out, trailer + 8)

def decodeAt : Format → ByteArray → Nat → Except Error (ByteArray × Nat)
  | .raw => rawAt
  | .zlib => zlibAt
  | .gzip => gzipAt

/-- One stream at the start of `input`: its output and the bytes after it. -/
def decode (format : Format) (input : ByteArray) : Except Error (ByteArray × ByteArray) := do
  let (out, next) ← decodeAt format input 0
  return (out, input.extract next input.size)

def startsGzipMember (input : ByteArray) (i : Nat) : Bool :=
  i + 1 < input.size && input.get! i == 31 && input.get! (i + 1) == 139

/-- The whole input as one stream, or for gzip as a series of members (RFC
1952, section 2.2), their outputs concatenated. -/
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
