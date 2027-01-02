import Translated.Deflate

/-!
# `core:deflate` as `wado lean` translates it

`mise run translate` writes `Translated/Deflate.lean` from `harness/deflate_entry.wado`,
whose `deflate` and `inflate` call `compress` and `decompress` on the zlib
format. These checks run the translations: what `deflate` writes at each
level, `inflate` reads back; for one sample at level 9, `deflate` writes the
bytes the Wasm build writes; what `deflate_pieces` writes through a
`DeflateStream`, in pieces and across flushes, `inflate` reads back; and
`inflate` rejects a stream that is not zlib.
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

def ints (xs : List Nat) : «core:prelude/list.wado/List<i32>» :=
  ⟨(xs.map Int32.ofNat).toArray, Int32.ofNat xs.length⟩

def bools (xs : List Bool) : «core:prelude/list.wado/List<bool>» := ⟨xs.toArray, Int32.ofNat xs.length⟩

/-- What `deflate_pieces` writes of `sample` as a zlib stream at `level`, in
the pieces `cuts` lists with a flush after those `flushes` marks, read back by
`inflate`. -/
def streamed (level : Nat) (cuts : List Nat) (flushes : List Bool) : Option (Array UInt8) :=
  match Wado.run 1000000 (do
      init
      inflate (← deflate_pieces sample .Zlib (Int32.ofNat level) (ints cuts) (bools flushes))) with
  | .ok (.Some out) => some (held out)
  | _ => none

/-- A match that runs to the end of the input, whose comparison reads the
bytes past it. -/
def repeats : Bytes := bytes "abcabcabcabcabcabcabcabcabcabcabcabcabcabcabc"

#guard (List.range 10).all fun level =>
  (match Wado.run 1000000 (do
      init
      inflate (← deflate_pieces repeats .Zlib (Int32.ofNat level) (ints []) (bools []))) with
    | .ok (.Some out) => held out == held repeats
    | _ => false)

#guard (List.range 10).all fun level =>
  [([], []), ([5, 3], [true, false]), ([1, 1, 1], [true, true, true]), ([7], [false])].all fun (cuts, flushes) =>
    streamed level cuts flushes == some (held sample)

#guard (match Wado.run 1000000 (init *> inflate (bytes "garbage")) with
  | .ok .None => true
  | _ => false)

end TranslatedDeflate
