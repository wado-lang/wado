# Lean TODO

## New models

- [ ] `package-zstd`: Zstandard (RFC 8878). Done when its decoder is proved to
  return what a Lean decoder written from the RFC returns, and decoding what
  its encoder writes returns the input.
- [ ] `package-re`, redesigned. Done when its matcher is proved to answer as
  ECMA-262's pattern semantics answer, for every pattern it accepts.

## `core:deflate`

- [ ] Prove that `InflateStream::update`, fed a zlib stream or a gzip member in
  pieces, decodes what `decode_whole` decodes from the whole input, however the
  input is split. Only a raw stream is proved, and only through calls on a
  nonempty input.
- [ ] The proofs of `InflateStream::update` bound a call's heap by its
  `max_output` rather than by what the spec writes. So they cover no call
  allowed 2^29 bytes or more, and `update`'s default of `i32::MAX` is outside
  them.
- [ ] A fast decoder, proved equal to the spec one
- [ ] The proofs bound the heap's frontier by every block handed out so far:
  no proof shows the allocator reusing a block given back. So a theorem over
  a run of calls holds only where all its allocations together fit in 4 GiB,
  and a long stream decoded in many calls falls outside it.

## `wado lean`

- [ ] Prove that a Wasm build does what its translation does, on the Lean model
  of Wasm that SpecTec generates from the specification. This waits for
  SpecTec's Lean backend to land in `Wasm-DSL/spectec`. Until then,
  `lean-oracle-deflate` compares the Wasm build of `core:deflate` with the spec
  on random streams, and a miscompilation no stream reaches goes unseen.
- [ ] Translate a `Shared` cell of an aggregate
- [ ] Revisit how the translation handles `&`, `&mut` and `Shared` once
  [WEP: Second-Class References](../docs/wep-2026-12-22-second-class-references.md)
  is complete. Until then the translation's refusals stand.
- [ ] Translate recursion
