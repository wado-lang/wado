import Zlib

/-!
# The oracle

Judges a corpus `lean/harness/deflate_corpus.wado` wrote against the
specification in `Zlib`, and reports how fast the specification decoded it.

- What core:deflate compressed must decompress, by the specification, to its
  input.
- What core:deflate's `decompress` and `decode` made of a damaged stream must be
  what the specification's do, or both must refuse it. So must what an
  `InflateStream` made of it, handed the stream in pieces cut at random. The gzip header
  `decode` read must agree with `gzipHeader`'s, as the proofs state it.
- core:deflate's checksums must be the specification's.

Every disagreement is printed, and its stream written beside the corpus, as
`<corpus>.<n>.bin`, for a test to replay.
-/

open Zlib

structure Cursor where
  data : ByteArray
  pos : Nat

/-- The next `n` bytes, or an error where the corpus ends before them: a
record cut short is a broken corpus, not bytes to judge. -/
def Cursor.take (c : Cursor) (n : Nat) : IO (ByteArray × Cursor) :=
  if c.pos + n ≤ c.data.size then pure (c.data.extract c.pos (c.pos + n), { c with pos := c.pos + n })
  else throw (IO.userError s!"the corpus ends at {c.data.size}, inside a record of {n} bytes at {c.pos}")

def Cursor.u8 (c : Cursor) : IO (Nat × Cursor) := do
  let (b, c) ← c.take 1
  return (b[0]!.toNat, c)

def Cursor.u32 (c : Cursor) : IO (Nat × Cursor) := do
  let (b, c) ← c.take 4
  return ((List.range 4).foldl (fun v k => v + b[k]!.toNat * 256 ^ k) 0, c)

/-- A byte that is 0 or 1. -/
def Cursor.flag (c : Cursor) : IO (Bool × Cursor) := do
  match ← c.u8 with
  | (0, c) => return (false, c)
  | (1, c) => return (true, c)
  | (n, _) => throw (IO.userError s!"{n} at {c.pos} is neither 0 nor 1")

def Cursor.bytes (c : Cursor) : IO (ByteArray × Cursor) := do
  let (len, c) ← c.u32
  c.take len

def Cursor.format (c : Cursor) : IO (Format × Cursor) := do
  match ← c.u8 with
  | (0, c) => return (.raw, c)
  | (1, c) => return (.zlib, c)
  | (2, c) => return (.gzip, c)
  | (n, _) => throw (IO.userError s!"unknown format {n} at {c.pos}")

/-- The gzip header core:deflate's `decode` read, as the corpus holds it: the
name and comment as the UTF-8 of its strings, an absent field as empty. -/
structure WadoHeader where
  text : Bool
  hcrc : Bool
  mtime : Nat
  os : Nat
  extra : ByteArray
  name : ByteArray
  comment : ByteArray

def Cursor.header (c : Cursor) : IO (Option WadoHeader × Cursor) := do
  let (present, c) ← c.flag
  if !present then return (none, c)
  let (text, c) ← c.flag
  let (hcrc, c) ← c.flag
  let (mtime, c) ← c.u32
  let (os, c) ← c.u32
  let (extra, c) ← c.bytes
  let (name, c) ← c.bytes
  let (comment, c) ← c.bytes
  return (some { text, hcrc, mtime, os, extra, name, comment }, c)

/-- What core:deflate answered: its output and, for `decode`, how many bytes it
left and the header it read; or the error it gave, as text. -/
inductive Answer where
  | ok (out : ByteArray) (rest : Nat) (header : Option WadoHeader)
  | err (why : String)

def Cursor.answer (c : Cursor) (fromDecode : Bool) : IO (Answer × Cursor) := do
  let (failed, c) ← c.flag
  let (payload, c) ← c.bytes
  if failed then return (.err (String.fromUTF8! payload), c)
  if !fromDecode then return (.ok payload 0 none, c)
  let (rest, c) ← c.u32
  let (header, c) ← c.header
  return (.ok payload rest header, c)

/-- A field FNAME or FCOMMENT as `TranslatedInflateGzip.TextAgrees` judges it: empty
where the spec has none, and the spec's bytes where they are UTF-8. Wado
replaces bytes that are not, which the spec leaves open. -/
def textAgrees (wado : ByteArray) : Option ByteArray → Bool
  | none => wado.size == 0
  | some s => !Utf8.validFrom s s.size 0 || wado == s

/-- core:deflate's header against the spec's, field by field, as
`TranslatedInflateGzip.HeaderAgrees` states them. -/
def headerAgrees : Option WadoHeader → Option GzipHeader → Bool
  | none, none => true
  | some w, some h =>
    w.text == h.text && w.hcrc == h.hcrc && w.mtime == h.mtime.toNat && w.os == h.os &&
      w.extra == h.extra.getD .empty && textAgrees w.name h.name && textAgrees w.comment h.comment
  | _, _ => false

structure Tally where
  encodes : Nat := 0
  decodes : Nat := 0
  checksums : Nat := 0
  bothOk : Nat := 0
  bothErr : Nat := 0
  headers : Nat := 0
  failures : Nat := 0
  specNanos : Nat := 0
  specBytes : Nat := 0
  checksumNanos : Nat := 0
  checksumBytes : Nat := 0

def timed (f : Unit → α) : IO (α × Nat) := do
  let start ← IO.monoNanosNow
  let a ← IO.lazyPure f
  let stop ← IO.monoNanosNow
  return (a, stop - start)

def fail (corpus : String) (t : Tally) (what : String) (stream : ByteArray) : IO Tally := do
  let path := s!"{corpus}.{t.failures}.bin"
  IO.FS.writeBinFile path stream
  IO.println s!"FAIL {what} [{path}]"
  return { t with failures := t.failures + 1 }

/-- Judges one of core:deflate's answers against the specification's. -/
def compare (corpus : String) (t : Tally) (what : String) (stream : ByteArray)
    (wado : Answer) (spec : Except Zlib.Error (ByteArray × Nat × Option GzipHeader)) : IO Tally :=
  match wado, spec with
  | .ok out rest header, .ok (specOut, specRest, specHeader) =>
    if out != specOut || rest != specRest then
      fail corpus t s!"{what}: core:deflate gives {out.size} bytes leaving {rest}, spec {specOut.size} leaving {specRest}" stream
    else if !headerAgrees header specHeader then
      fail corpus t s!"{what}: core:deflate's gzip header differs from the spec's" stream
    else pure { t with bothOk := t.bothOk + 1, headers := t.headers + if header.isSome then 1 else 0 }
  | .err _, .error _ => pure { t with bothErr := t.bothErr + 1 }
  | .ok out rest _, .error e =>
    fail corpus t s!"{what}: core:deflate gives {out.size} bytes leaving {rest}, spec refuses: {repr e}" stream
  | .err why, .ok (specOut, _) =>
    fail corpus t s!"{what}: core:deflate refuses ({why}), spec gives {specOut.size} bytes" stream

/-- Whether the spec decodes `stream`, which core:deflate wrote of `plain`, to
`plain`. -/
def judgeEncoded (corpus : String) (t : Tally) (what : String) (format : Format) (plain stream : ByteArray) :
    IO Tally := do
  let (got, ns) ← timed fun _ => decompress format stream
  let t := { t with encodes := t.encodes + 1, specNanos := t.specNanos + ns,
                    specBytes := t.specBytes + plain.size }
  match got with
  | .ok out =>
    if out == plain then pure t
    else fail corpus t s!"{what}: spec decodes {out.size} bytes, input was {plain.size}" stream
  | .error e => fail corpus t s!"{what}: spec refuses core:deflate's output: {repr e}" stream

partial def judge (corpus : String) (c : Cursor) (t : Tally) : IO Tally := do
  if c.pos ≥ c.data.size then return t
  let (tag, c) ← c.u8
  match tag with
  | 1 =>
    let (format, c) ← c.format
    let (level, c) ← c.u8
    let (strategy, c) ← c.u8
    let (plain, c) ← c.bytes
    let (stream, c) ← c.bytes
    judge corpus c (← judgeEncoded corpus t s!"{repr format} level {level} strategy {strategy}" format plain stream)
  | 2 =>
    let (format, c) ← c.format
    let (stream, c) ← c.bytes
    let (wadoDecompress, c) ← c.answer false
    let (wadoDecode, c) ← c.answer true
    let (wadoSplit, c) ← c.answer true
    let t := { t with decodes := t.decodes + 1 }
    let t ← compare corpus t s!"{repr format} decompress" stream wadoDecompress
      ((·, 0, none) <$> decompress format stream)
    -- A member `decode` reads has a header `gzipHeader` reads.
    let specHeader := if format == .gzip then (gzipHeader stream 0).toOption.map (·.1) else none
    let spec := decode format stream
    let t ← compare corpus t s!"{repr format} decode" stream wadoDecode
      ((fun (out, rest) => (out, rest.size, specHeader)) <$> spec)
    -- An `InflateStream` reads past a gzip header without keeping it.
    let t ← compare corpus t s!"{repr format} InflateStream in pieces" stream wadoSplit
      ((fun (out, rest) => (out, rest.size, none)) <$> spec)
    judge corpus c t
  | 4 =>
    let (format, c) ← c.format
    let (windowBits, c) ← c.u8
    let (plain, c) ← c.bytes
    let (stream, c) ← c.bytes
    judge corpus c (← judgeEncoded corpus t s!"{repr format} DeflateStream window_bits {windowBits}" format plain stream)
  | 3 =>
    let (data, c) ← c.bytes
    let (adler, c) ← c.u32
    let (crc, c) ← c.u32
    let ((specAdler, specCrc), ns) ← timed fun _ => (adler32 data, crc32 data)
    let t := { t with checksums := t.checksums + 1, checksumNanos := t.checksumNanos + ns,
                      checksumBytes := t.checksumBytes + data.size }
    let t ← if specAdler.toNat == adler && specCrc.toNat == crc then pure t
      else fail corpus t s!"checksums of {data.size} bytes differ" data
    judge corpus c t
  | _ => throw (IO.userError s!"unknown record tag {tag} at {c.pos - 1}")

def main (args : List String) : IO UInt32 := do
  let [corpus] := args | do
    IO.eprintln "usage: deflate-oracle <corpus>"
    return 2
  let start ← IO.monoNanosNow
  let data ← IO.FS.readBinFile corpus
  let t ← judge corpus { data, pos := 0 } {}
  let total := (← IO.monoNanosNow) - start
  let rate (bytes nanos : Nat) : String :=
    let mbps := bytes.toFloat / 1e6 / (nanos.toFloat / 1e9)
    s!"{mbps.round.toUInt64} MB/s"
  IO.println s!"lean: {t.encodes} encodes, {t.decodes} damaged streams ({t.bothOk} answers both Ok, {t.headers} of them with a gzip header, {t.bothErr} both Err), {t.checksums} checksums"
  IO.println s!"lean: spec decompress {rate t.specBytes t.specNanos}, adler32+crc32 {rate t.checksumBytes t.checksumNanos}, whole run {(total.toFloat / 1e9)} s"
  IO.println s!"lean: {t.failures} disagreements"
  return if t.failures == 0 then 0 else 1
