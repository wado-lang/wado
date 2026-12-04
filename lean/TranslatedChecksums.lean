import Translated.Zlib
import Zlib.Checksum

/-!
# `core:zlib`'s checksums as `wado lean` translates them

`mise run lean-translate` writes `Translated/Zlib.lean` from `core:zlib`'s
source, and this file checks the translation of `crc32` against the definition
in `Zlib.Checksum` on sample inputs. `TranslatedAdler32` and
`TranslatedAdler32Linear` prove `adler32` and `adler32_linear` equal to their
definition on every input.
-/

open Translated

namespace TranslatedChecksums

/-- `bytes` as the `List<u8>` a Wado caller passes. -/
def list (bytes : ByteArray) : «core:prelude/list.wado/List<u8>» :=
  ⟨bytes.data, Int32.ofNat bytes.size⟩

/-- `f` applied to all of `bytes`, with fuel for every loop it runs. A loop
of `n` iterations takes `n + 1`, the last for the test that leaves it, and the
longest is one iteration a byte, or the 256 that build the CRC-32 table. -/
def whole (f : UInt32 → «core:prelude/list.wado/List<u8>» → Int32 → Int32 → Wado.M UInt32)
    (init : UInt32) (bytes : ByteArray) : Option UInt32 :=
  (Wado.run (max bytes.size 256 + 1)
    (Translated.init *> f init (list bytes) 0 (Int32.ofNat bytes.size))).toOption

def samples : List ByteArray :=
  ["", "a", "123456789", String.ofList (List.replicate 6000 'z')].map String.toUTF8 ++
    [⟨(Array.range 70001).map (·.toUInt8)⟩]

#guard samples.all fun b => whole crc32 0 b == some (Zlib.crc32 b)

end TranslatedChecksums
