# Lean TODO

## New models

- [ ] `package-zstd`: Zstandard (RFC 8878). Done when its decoder is proved to
  return what a Lean decoder written from the RFC returns, and decoding what
  its encoder writes returns the input.
- [ ] `package-re`, redesigned. Done when its matcher is proved to answer as
  ECMA-262's pattern semantics answer, for every pattern it accepts.

## `core:deflate`

- [ ] A run of `update` calls is proved only where every call's input is
  nonempty: an empty call is not shown to keep the stream as it was.
- [ ] A run of `update` calls over a whole valid stream, raw, zlib or gzip, is
  not shown to end it with no call failing. So its agreement with `inflateAt`,
  `zlibAt` or `gzipAt` covers only a run that does.
- [ ] A gzip member streamed under a `window_bits` below 15 is not shown to
  decode what `gzipAt` writes. Its calls are proved to follow the spec's blocks
  under that window, but no proof relates a run under a smaller window to one
  under 32 KiB.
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
