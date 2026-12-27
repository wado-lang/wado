# Lean TODO

## New models

- [ ] `package-zstd`: Zstandard (RFC 8878), designed for proof from the start.
  Done when its decoder is proved to return what a Lean decoder written from
  the RFC returns, and decoding what its encoder writes returns the input.
- [ ] `package-re`, redesigned for proof. Done when its matcher is proved to
  answer as ECMA-262's pattern semantics answer, for every pattern it accepts.

## `core:deflate`

- [ ] Prove that `InflateStream::update`, fed an input in pieces, decodes what
  `decode_whole` decodes from the whole input, however the input is split
- [ ] Prove that the Wasm build of `core:deflate` does what its translation does,
  on the Lean model of Wasm that SpecTec generates from the specification. This
  waits for SpecTec's Lean backend to land in `Wasm-DSL/spectec`. Until then,
  `lean-deflate-check` compares the Wasm build with the spec on random streams,
  and a miscompilation no stream reaches goes unseen.
- [ ] A fast decoder, proved equal to the spec one

## `wado lean`

- [ ] Translate a `Shared` cell of an aggregate
- [ ] Translate a `&` to a place of a type mutated in place as Wado means it,
  a read through it seeing what the place holds then, in place of refusing
  one held across a write
- [ ] Translate recursion
