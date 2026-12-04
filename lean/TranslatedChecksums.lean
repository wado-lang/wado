import Translated.Zlib
import Zlib.Checksum

/-!
# `core:zlib`'s checksums as `wado lean` translates them

`mise run lean-translate` writes `Translated/Zlib.lean` from `core:zlib`'s
source, and this file checks the translation of `crc32` against the definition
in `Zlib.Checksum` on sample inputs. `TranslatedAdler32` proves `adler32`
equal to its definition on every input.
-/

open Translated

namespace TranslatedChecksums

/-- A live `ListView<u8>` of `bytes`, and a memory holding them written from
address 0, whose one cell is the view's `released`, `false`. -/
def viewed (bytes : ByteArray) : «core:linear/ListView<u8>» × Wado.Mem :=
  ({ (default : «core:linear/ListView<u8>») with len := Int32.ofNat bytes.size, released := ⟨0⟩ },
    ⟨bytes, ⟨Array.replicate bytes.size 1⟩, [], [], #[0]⟩)

/-- `f` applied to all of `bytes`, with fuel for every loop it runs. A loop
of `n` iterations takes `n + 1`, the last for the test that leaves it, and the
longest is one iteration a byte, or the 256 that build the CRC-32 table. -/
def whole (f : UInt32 → «core:linear/ListView<u8>» → Int32 → Int32 → Wado.M UInt32)
    (init : UInt32) (bytes : ByteArray) : Option UInt32 :=
  let (view, mem) := viewed bytes
  (((Translated.init *> f init view 0 (Int32.ofNat bytes.size)).run' mem)
    (max bytes.size 256 + 1)).toOption

def samples : List ByteArray :=
  ["", "a", "123456789", String.ofList (List.replicate 6000 'z')].map String.toUTF8 ++
    [⟨(Array.range 70001).map (·.toUInt8)⟩]

#guard samples.all fun b => whole crc32 0 b == some (Zlib.crc32 b)

end TranslatedChecksums
