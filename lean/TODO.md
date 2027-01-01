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
- [ ] A gzip member streamed under a `window_bits` below 15 is not shown to
  end with no call failing, even where no distance in it reaches past that
  window.
- [ ] A fast decoder, proved equal to the spec one
- [ ] The proofs bound the bytes a call of `update` stages by all the input the
  stream has taken, not by what it keeps unread and the call's input. So a run
  of calls is proved only where all its input is under 2^30 bytes, however
  small each call is.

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
