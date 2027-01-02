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

theorem skip_go (data : ByteArray) :
    ∀ n i fuel, (∀ t, i ≤ t → t < i + n → data[t]!.toNat ≠ 0) → i + n ≤ data.size → n < fuel →
      skipZeroTerminated.go data i fuel = skipZeroTerminated.go data (i + n) (fuel - n) := by
  intro n
  induction n with
  | zero => intro i fuel _ _ _; rfl
  | succ n ih =>
    intro i fuel hz hs hf
    obtain ⟨f, rfl⟩ : ∃ f, fuel = f + 1 := ⟨fuel - 1, by omega⟩
    have hi : i < data.size := by omega
    have h0 := hz i (Nat.le_refl _) (by omega)
    rw [getElem!_pos data i hi] at h0
    simp only [skipZeroTerminated.go, byteAt, hi, dite_true, bind, Except.bind, beq_iff_eq, h0, ↓reduceIte]
    rw [ih (i + 1) f (fun t h1 h2 => hz t (by omega) (by omega)) (by omega) (by omega)]
    congr 1 <;> omega

/-- Where the field at `i` ends: past its zero byte, or an error where it has
none. -/
theorem skip_eq (data : ByteArray) (i k : Nat) (hik : i ≤ k) (hk : k ≤ data.size)
    (hz : ∀ t, i ≤ t → t < k → data[t]!.toNat ≠ 0) (hend : k < data.size → data[k]!.toNat = 0) :
    (k < data.size → skipZeroTerminated data i = .ok (k + 1)) ∧
      (k = data.size → ∃ e, skipZeroTerminated data i = .error e) := by
  unfold skipZeroTerminated
  rw [skip_go data (k - i) i _ (fun t h1 h2 => hz t h1 (by omega)) (by omega) (by omega),
    show i + (k - i) = k by omega, show data.size - i + 1 - (k - i) = (data.size - k) + 1 by omega]
  refine ⟨fun hlt => ?_, fun heq => ?_⟩
  · have h0 := hend hlt
    rw [getElem!_pos data k hlt] at h0
    simp [skipZeroTerminated.go, byteAt, hlt, bind, Except.bind, pure, Except.pure, h0]
  · subst heq
    exact ⟨.header "unterminated string", by simp [skipZeroTerminated.go, byteAt, bind, Except.bind]⟩

/-- A gzip member's header (RFC 1952 section 2.3.1). An optional field FLG
leaves out is `none`. FNAME and FCOMMENT are the bytes before their zero byte:
the RFC names them ISO 8859-1, and `core:deflate` reads them as UTF-8
(`Zlib/Utf8.lean`). XFL is not read: a decompressor "need not examine" it
(section 2.3.1.2). -/
structure GzipHeader where
  /-- FTEXT: "the file is probably ASCII text". -/
  text : Bool
  /-- FHCRC: "a CRC16 for the gzip header is present". -/
  hcrc : Bool
  mtime : UInt32
  os : Nat
  extra : Option ByteArray
  name : Option ByteArray
  comment : Option ByteArray
  deriving Inhabited

/-- The four bytes at `i`, least significant first, as RFC 1952 stores numbers.
Past the input a byte reads as zero, where only a member that fails reads it. -/
def le32At (input : ByteArray) (i : Nat) : UInt32 :=
  ((input.get! i).toNat + (input.get! (i + 1)).toNat * 256 + (input.get! (i + 2)).toNat * 65536 +
    (input.get! (i + 3)).toNat * 16777216).toUInt32

/-- FLG of the member at `start`, past the checks of the four bytes it ends. -/
def gzipFlags (input : ByteArray) (start : Nat) : Except Error Nat := do
  -- "ID1 = 31 (0x1f, \037), ID2 = 139 (0x8b, \213)"
  if (← byteAt input start "truncated header") != 31 then throw (.header "magic")
  if (← byteAt input (start + 1) "truncated header") != 139 then throw (.header "magic")
  -- "CM = 0-7 are reserved. CM = 8 denotes the "deflate" compression method"
  if (← byteAt input (start + 2) "truncated header") != 8 then throw (.header "compression method")
  let flg ← byteAt input (start + 3) "truncated header"
  -- Bits 5 to 7 are reserved.
  if flg &&& 0xE0 != 0 then throw (.header "reserved flags")
  return flg

/-- FEXTRA, where `on`: XLEN, two bytes, then XLEN bytes; and where it ends. -/
def extraField (input : ByteArray) (on : Bool) (i : Nat) : Except Error (Option ByteArray × Nat) :=
  if on then do
    let xlen := (← byteAt input i "extra field") + (← byteAt input (i + 1) "extra field") * 256
    return (some (input.extract (i + 2) (i + 2 + xlen)), i + 2 + xlen)
  else pure (none, i)

/-- FNAME or FCOMMENT, where `on`: each is "terminated by a zero byte"; and
where it ends, past that byte. -/
def zeroTerminated (input : ByteArray) (on : Bool) (i : Nat) : Except Error (Option ByteArray × Nat) :=
  if on then do
    let j ← skipZeroTerminated input i
    return (some (input.extract i (j - 1)), j)
  else pure (none, i)

/-- The header of the member at `start` (RFC 1952 section 2.3) and where it
ends, read as section 2.3.1.2 requires: "A compliant decompressor must check
ID1, ID2, and CM", "must examine FEXTRA/XLEN, FNAME, FCOMMENT and FHCRC at least
so it can skip over the optional fields", and "must give an error indication if
any reserved bit is non-zero". It "need not examine any other part of the header
or trailer"; what this decoder does with the rest is listed in
`lean/README.md`. MTIME, OS and the extra field's bytes are read where
they lie, and do not fail where they run past the input: a header that ends past
it fails the member (`gzipAt`). XLEN and the zero byte of FNAME and FCOMMENT
must lie within it. -/
def gzipHeader (input : ByteArray) (start : Nat) : Except Error (GzipHeader × Nat) := do
  let flg ← gzipFlags input start
  -- MTIME, XFL and OS take the six bytes after FLG.
  let extra ← extraField input (flg &&& 0x04 != 0) (start + 10)
  let name ← zeroTerminated input (flg &&& 0x08 != 0) extra.2
  let comment ← zeroTerminated input (flg &&& 0x10 != 0) name.2
  return ({ text := flg &&& 0x01 != 0, hcrc := flg &&& 0x02 != 0, mtime := le32At input (start + 4),
            os := (input.get! (start + 9)).toNat, extra := extra.1, name := name.1, comment := comment.1 },
    -- FHCRC: the CRC16, skipped.
    if flg &&& 0x02 != 0 then comment.2 + 2 else comment.2)

/-- Where the header of the member at `start` ends. -/
def gzipHeaderEnd (input : ByteArray) (start : Nat) : Except Error Nat :=
  (·.2) <$> gzipHeader input start

theorem gzipHeaderEnd_eq (input : ByteArray) (start : Nat) :
    gzipHeaderEnd input start = gzipHeader input start >>= fun r => pure r.2 := by
  unfold gzipHeaderEnd
  cases gzipHeader input start <;> rfl

/-- One member at `start`: its header, its compressed blocks under `window`,
then their CRC-32 and size. -/
def gzipAt (input : ByteArray) (start : Nat) (window : Nat := 32768) : Except Error (ByteArray × Nat) := do
  let i ← gzipHeaderEnd input start
  if i > input.size then throw (.header "header extends past the end")
  let (out, trailer) ← rawAt input i window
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
