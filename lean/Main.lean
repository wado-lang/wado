import Zlib

/-!
# The oracle

Judges a corpus `lean/harness/zlib_corpus.wado` wrote against the
specification in `Zlib`, and reports how fast the specification decoded it.

- What core:zlib compressed must decompress, by the specification, to its
  input.
- What core:zlib's `decompress` and `decode` made of a damaged stream must be
  what the specification's do, or both must refuse it.
- core:zlib's checksums must be the specification's.

Every disagreement is printed, and its stream written beside the corpus, as
`<corpus>.<n>.bin`, for a test to replay.
-/

open Zlib

structure Cursor where
  data : ByteArray
  pos : Nat

def Cursor.u8 (c : Cursor) : Nat × Cursor :=
  (c.data.get! c.pos |>.toNat, { c with pos := c.pos + 1 })

def Cursor.u32 (c : Cursor) : Nat × Cursor :=
  let v := (List.range 4).foldl (fun v k => v + (c.data.get! (c.pos + k)).toNat * 256 ^ k) 0
  (v, { c with pos := c.pos + 4 })

def Cursor.bytes (c : Cursor) : ByteArray × Cursor :=
  let (len, c) := c.u32
  (c.data.extract c.pos (c.pos + len), { c with pos := c.pos + len })

def Cursor.format (c : Cursor) : Format × Cursor :=
  match c.u8 with
  | (0, c) => (.raw, c)
  | (1, c) => (.zlib, c)
  | (_, c) => (.gzip, c)

/-- What core:zlib answered: its output and, for `decode`, how many bytes it
left; or the error it gave, as text. -/
inductive Answer where
  | ok (out : ByteArray) (rest : Nat)
  | err (why : String)

def Cursor.answer (c : Cursor) (withRest : Bool) : Answer × Cursor :=
  let (status, c) := c.u8
  let (payload, c) := c.bytes
  if status != 0 then (.err (String.fromUTF8! payload), c)
  else if withRest then
    let (rest, c) := c.u32
    (.ok payload rest, c)
  else (.ok payload 0, c)

structure Tally where
  encodes : Nat := 0
  decodes : Nat := 0
  checksums : Nat := 0
  bothOk : Nat := 0
  bothErr : Nat := 0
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

/-- Judges one of core:zlib's answers against the specification's. -/
def compare (corpus : String) (t : Tally) (what : String) (stream : ByteArray)
    (wado : Answer) (spec : Except Zlib.Error (ByteArray × Nat)) : IO Tally :=
  match wado, spec with
  | .ok out rest, .ok (specOut, specRest) =>
    if out == specOut && rest == specRest then pure { t with bothOk := t.bothOk + 1 }
    else fail corpus t s!"{what}: core:zlib gives {out.size} bytes leaving {rest}, spec {specOut.size} leaving {specRest}" stream
  | .err _, .error _ => pure { t with bothErr := t.bothErr + 1 }
  | .ok out rest, .error e =>
    fail corpus t s!"{what}: core:zlib gives {out.size} bytes leaving {rest}, spec refuses: {repr e}" stream
  | .err why, .ok (specOut, _) =>
    fail corpus t s!"{what}: core:zlib refuses ({why}), spec gives {specOut.size} bytes" stream

partial def judge (corpus : String) (c : Cursor) (t : Tally) : IO Tally := do
  if c.pos ≥ c.data.size then return t
  let (tag, c) := c.u8
  match tag with
  | 1 =>
    let (format, c) := c.format
    let (level, c) := c.u8
    let (strategy, c) := c.u8
    let (plain, c) := c.bytes
    let (stream, c) := c.bytes
    let (got, ns) ← timed fun _ => decompress format stream
    let t := { t with encodes := t.encodes + 1, specNanos := t.specNanos + ns,
                      specBytes := t.specBytes + plain.size }
    let what := s!"{repr format} level {level} strategy {strategy}"
    let t ← match got with
      | .ok out =>
        if out == plain then pure t
        else fail corpus t s!"{what}: spec decodes {out.size} bytes, input was {plain.size}" stream
      | .error e => fail corpus t s!"{what}: spec refuses core:zlib's output: {repr e}" stream
    judge corpus c t
  | 2 =>
    let (format, c) := c.format
    let (stream, c) := c.bytes
    let (wadoDecompress, c) := c.answer false
    let (wadoDecode, c) := c.answer true
    let t := { t with decodes := t.decodes + 1 }
    let t ← compare corpus t s!"{repr format} decompress" stream wadoDecompress
      ((·, 0) <$> decompress format stream)
    let t ← compare corpus t s!"{repr format} decode" stream wadoDecode
      ((fun (out, rest) => (out, rest.size)) <$> decode format stream)
    judge corpus c t
  | 3 =>
    let (data, c) := c.bytes
    let (adler, c) := c.u32
    let (crc, c) := c.u32
    let ((specAdler, specCrc), ns) ← timed fun _ => (adler32 data, crc32 data)
    let t := { t with checksums := t.checksums + 1, checksumNanos := t.checksumNanos + ns,
                      checksumBytes := t.checksumBytes + data.size }
    let t ← if specAdler.toNat == adler && specCrc.toNat == crc then pure t
      else fail corpus t s!"checksums of {data.size} bytes differ" data
    judge corpus c t
  | _ => throw (IO.userError s!"unknown record tag {tag} at {c.pos - 1}")

def main (args : List String) : IO UInt32 := do
  let [corpus] := args | do
    IO.eprintln "usage: zlib-oracle <corpus>"
    return 2
  let start ← IO.monoNanosNow
  let data ← IO.FS.readBinFile corpus
  let t ← judge corpus { data, pos := 0 } {}
  let total := (← IO.monoNanosNow) - start
  let rate (bytes nanos : Nat) : String :=
    let mbps := bytes.toFloat / 1e6 / (nanos.toFloat / 1e9)
    s!"{mbps.round.toUInt64} MB/s"
  IO.println s!"lean: {t.encodes} encodes, {t.decodes} damaged streams ({t.bothOk} answers both Ok, {t.bothErr} both Err), {t.checksums} checksums"
  IO.println s!"lean: spec decompress {rate t.specBytes t.specNanos}, adler32+crc32 {rate t.checksumBytes t.checksumNanos}, whole run {(total.toFloat / 1e9)} s"
  IO.println s!"lean: {t.failures} disagreements"
  return if t.failures == 0 then 0 else 1
