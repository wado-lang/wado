# Lean TODO

## New models

- [ ] `package-zstd`: Zstandard (RFC 8878). Done when its decoder is proved to
  return what a Lean decoder written from the RFC returns, and decoding what
  its encoder writes returns the input.
- [ ] `package-re`, redesigned. Done when its matcher is proved to answer as
  ECMA-262's pattern semantics answer, for every pattern it accepts.

## `core:deflate`

- [ ] `DeflateStream` is not translated, so no proof covers streaming
  compression: a change to `update`, `flush`, `finish`, `params` or `reset`
  breaks no theorem. Done when what the calls return, however the input is
  split and wherever `flush` or `params` falls, `decode` decodes to the input.
- [ ] `InflateStream::next_stream` and `InflateStream::reset` are not proved,
  so a stream decoding a second gzip member, or reused after `reset`, is not
  shown to decode as the spec does.
- [ ] `inflate_sync_find` and `compress_bound` are not proved: no theorem says
  `compress_bound` bounds what `compress` writes, or which offset
  `inflate_sync_find` returns for the first sync point (`00 00 FF FF`) at or
  after `start`, and that it returns `-1` where there is none.

## `wado lean`

- [ ] Prove that a Wasm build does what its translation does, on the Lean model
  of Wasm that SpecTec generates from the specification. This waits for
  SpecTec's Lean backend to land in `Wasm-DSL/spectec`. Until then,
  `lean-oracle-deflate` compares the Wasm build of `core:deflate` with the spec
  on random streams, and a miscompilation no stream reaches goes unseen.
- [ ] Translate a `Shared` cell of an aggregate
- [ ] Revisit what the translation refuses of `&`, `&mut` and `Shared`, now that
  [a `&` lends and is no type](../docs/wep-2026-12-22-second-class-references.md)
- [ ] Translate recursion
