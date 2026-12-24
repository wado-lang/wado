import Translated.Deflate

/-!
# `core:deflate` as `wado lean` translates it

`mise run translate` writes `Translated/Deflate.lean` from `harness/deflate_entry.wado`,
whose `deflate` and `inflate` reach all of `core:deflate`'s compressor and
decompressor. These checks run the translations: what `deflate` writes at each
level, `inflate` reads back; for one sample at level 9, `deflate` writes the
bytes the Wasm build writes; and `inflate` rejects a stream that is not zlib.
-/

open Translated

namespace TranslatedDeflate

abbrev Bytes := «core:prelude/list.wado/List<u8>»

def bytes (s : String) : Bytes :=
  ⟨s.toUTF8.data, Int32.ofNat s.utf8ByteSize⟩

/-- The bytes a list holds, without the capacity past them. -/
def held (b : Bytes) : Array UInt8 := b.repr.extract 0 b.used.toNatClampNeg

def roundtrip (input : Bytes) (level : Int32) : Option (Array UInt8) :=
  match Wado.run 1000000 (do init; inflate (← deflate input level)) with
  | .ok (.Some out) => some (held out)
  | _ => none

def sample : Bytes := bytes "hello, hello, hello, world"

#guard (List.range 10).all fun level =>
  roundtrip sample (Int32.ofNat level) == some (held sample)

-- What the Wasm build writes for `sample` at level 9.
#guard (match Wado.run 1000000 (init *> deflate sample 9) with
  | .ok out => held out
  | .error _ => #[]) ==
  #[120, 218, 203, 72, 205, 201, 201, 215, 81, 64, 165, 202, 243, 139, 114, 82,
    0, 124, 144, 9, 73]

#guard (match Wado.run 1000000 (init *> inflate (bytes "garbage")) with
  | .ok .None => true
  | _ => false)

end TranslatedDeflate
