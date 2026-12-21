# Lean TODO

- [ ] Prove `decompress` leaves no block it allocated in the heap
- [ ] Prove the allocator reuses freed blocks, and with it drop
  `decompress_gzip_eq`'s allowance of heap per member
- [ ] Where `zlibAt` fails, bound the output by what it writes before failing,
  not by 258 bytes per bit, so `decompress_eq` covers such an input past 2^18
  bytes
- [ ] A fast decoder, proved equal to the spec one
- [ ] Translate a `Shared` cell of an aggregate
- [ ] Translate a `&` to a place of a type mutated in place as Wado means it,
  a read through it seeing what the place holds then, in place of refusing
  one held across a write
- [ ] Translate recursion
- [ ] Prove that the Wasm build of `core:zlib` does what its translation does,
  on the Lean model of Wasm that SpecTec generates from the specification. This
  waits for SpecTec's Lean backend to land in `Wasm-DSL/spectec`. Until then,
  `lean-zlib-check` compares the Wasm build with the spec on random streams,
  and a miscompilation no stream reaches goes unseen.
