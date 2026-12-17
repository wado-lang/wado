# Lean

Lean 4 models of what parts of Wado must do, and proofs about them. The first
subject is `core:zlib`.

## core:zlib

`core:zlib` started as a port of zlib 1.3.1, and its output no longer matches
zlib's byte for byte. So "matches zlib" cannot be what makes it correct. Here
the RFCs are the standard instead:

- Decoding must give the output RFC 1951 assigns to a stream, or refuse a stream
  that has none.
- Encoding must give a stream that decodes, by RFC 1951, to the input.
- Adler-32 and CRC-32 must equal their definitions.

### Files

- `Zlib/Inflate.lean` decodes DEFLATE (RFC 1951). It is written from the RFC
  text in `wado-compiler/ref/`, each definition citing the sentence it
  follows, and it is meant to be read as the format's meaning. Its tables are
  the RFC's tables row for row. Each loop that consumes input takes as much
  fuel as there are bits left, so a proof can unfold it.
- `Zlib/Container.lean` reads the zlib (RFC 1950) and gzip (RFC 1952) wrappers,
  as `core:zlib`'s `decode` and `decompress` do, and a gzip member's header
  fields (`gzipHeader`).
- `Zlib/Utf8.lean` says which bytes are UTF-8 (RFC 3629), as `core:zlib` reads
  a gzip header's FNAME and FCOMMENT.
- `Zlib/GzipWrite.lean` writes a gzip header (`headerBytes`), and proves that
  `gzipHeader` reads back every field of one that is well-formed
  (`gzipHeader_headerBytes`).
- `Zlib/Canonical.lean` assigns Huffman codes by RFC 1951 section 3.2.2,
  apart from the decoder, and proves the decoder reads exactly those codes.
- `Zlib/Encode.lean` packs bits into bytes as the decoder reads them, and
  proves that a symbol's code, written there, reads back as the symbol.
- `Zlib/BlockWrite.lean` writes tokens and blocks (`tokenBits`, `stream`),
  and proves that the decoder inflates them to what the tokens expand to.
- `Zlib/ContainerWrite.lean` writes zlib streams and gzip members around
  blocks (`zlibBytes`, `gzipBytes`), and proves that `decode` and `decompress`
  read them back.
- `Zlib/Fuel.lean` proves the fuel never ends a loop of the decoder or of
  the containers.
- `Zlib/Checksum.lean` defines Adler-32 and CRC-32.
- `Zlib/Lz77.lean` models literals and back-references.
- `Main.lean` is `zlib-oracle`, which judges a corpus against the decoder.
- `harness/zlib_corpus.wado` writes that corpus with `core:zlib`.
- `Wado/Prelude.lean` is what `wado lean` output imports: the monad a
  translated function runs in, and the meaning of each operation Lean's own
  does not give, each citing the sentence of the specification it follows. A
  loop is `Wado.loop`, a structural recursion on the fuel over the locals its
  body writes, so a proof about a loop is an induction. Linear memory is
  Wasm's, pages of zeros that `memory.grow` adds to, and `realloc` runs the
  translated `core:allocator`, so blocks lie where the Wasm build puts them,
  for a build and a run [AGENTS.md](./AGENTS.md#rules) describes.
- `Wado/Lemmas.lean` holds what proofs about a translation share: running it
  step by step and through a loop, folds over a range of bytes, integers that
  do not wrap, loads from linear memory that holds known bytes, and SIMD lanes
  that do not wrap.
- `TranslatedListView.lean` reads a byte of a translated `ListView<u8>`.
- `TranslatedAdler32.lean` and `TranslatedCrc32.lean` prove the translated
  `adler32` and `crc32`, as `wado lean` translates them into
  `Translated/Deflate.lean`, equal to `Zlib/Checksum.lean`'s. Every proof
  about `core:zlib` reads that one translation, so a proof of a checksum covers
  the one the decompressor calls.
  `TranslatedAdler32Combine.lean` and `TranslatedCrc32Combine.lean` prove the
  translated `adler32_combine` and `crc32_combine` give the checksum of a
  concatenation.
- `TranslatedLoops.lean` checks the translation of `harness/loops.wado`, whose
  functions leave loops by `return`, by a `break` past two loops and by
  `continue`, and a `match` through a nested pattern, against what its tests
  assert.
- `TranslatedTraps.lean` checks the translation of `harness/traps.wado`,
  whose functions trap ahead of a unit payload, a panic or a guard's arm, on
  an array slot or a byte of linear memory never written, on a byte read
  after its block was freed or grown into another, and on a double free or a
  free whose allocator record was overwritten, and drop a value moved into a
  call once, against what its tests assert.
- `TranslatedGlobals.lean` checks the translation of `harness/globals.wado`,
  whose functions trap in an initializer of a global they only write, or read
  on a branch not taken, which `init` runs first as Wasm does.
- `TranslatedCells.lean` checks the translation of `harness/cells.wado`,
  whose functions write a `Shared` cell through one copy and read it through
  another, and lower a list into a `ListView`, against what its tests assert.
- `Translated/MatchWrites.lean` is `harness/match_writes.wado` as
  `wado lean --tests` translates it: its tests write through a binding of a
  `&mut` scrutinee, and each one's `#guard` runs it.
- `Translated/WideIntPatterns.lean` is `harness/wide_int_patterns.wado`,
  translated the same way: its tests match `i128` and `u128` values against
  literal patterns that need both 64-bit halves.
- `Translated/LoopNest.lean` is `harness/loop_nest.wado`, translated the same
  way: its test runs thirty nested loops, deeper than Lean elaborates within
  its default recursion depth.
- `TranslatedDeflate.lean` runs `core:zlib`'s whole compressor and
  decompressor, as `wado lean` translates `harness/zlib_entry.wado` into
  `Translated/Deflate.lean`. What `deflate` writes at each level, `inflate`
  reads back. For one sample at level 9, the bytes match what the Wasm build
  writes, and the compressor never reads a byte of linear memory that it did
  not write.
- `TranslatedInflateBits.lean` proves that the translated decompressor's bit
  buffer reads the bits the spec decoder reads.
- `TranslatedInflateTable.lean` models `inflate_table`'s main loop as `step`
  and proves the table it builds holds each code's entry where the code's bits
  index it.
  `TranslatedInflateTableRun.lean` proves one pass of a copy of the translated
  loop body runs `step`, and `TranslatedInflateTableLoop.lean` the whole loop.
  `TranslatedInflateTablePre.lean` and `TranslatedInflateTableSort.lean` run
  the code before the loop, and `TranslatedInflateTableMain.lean` the whole
  translated `inflate_table`. `TranslatedInflateTableHuffman.lean` ties the
  table to `Huffman.ofLengths`, and `TranslatedInflateTableEdge.lean` covers
  the lengths that form no complete code.
- `TranslatedInflateDecode.lean` proves the translated `InflateState::decode`
  reads a symbol from that table as `Huffman.decode` does, and
  `TranslatedInflateDist.lean` from the table of an empty or one-code distance
  code. `TranslatedInflateOutput.lean` proves the translated `Output` appends a
  literal as `emit` does and a match as `copyBack` does.
  `TranslatedInflateStored.lean` proves the translated `inflate_stored` is the
  spec's `stored`, from a bit buffer of under 40 bits.
- `TranslatedInflateSymbol.lean` splits the spec's `codes` into one `symbol`
  at a time. `TranslatedInflateCodes.lean` proves a pass of the translated
  `inflate_codes` past `inflate_fast` reads one, and
  `TranslatedInflateFast.lean` proves `inflate_fast` reads them while eight
  bytes of input remain. `TranslatedInflateCodesRun.lean` runs the whole
  `inflate_codes`.
- `TranslatedInflateDynamic.lean` ties the translated `read_dynamic_tables` to
  the spec's `dynamicTables`. `TranslatedInflateDynamicLens.lean` proves its
  loop reads the code lengths as `readLengths` does, and
  `TranslatedInflateDynamicRun.lean` runs the whole function.
- `TranslatedInflateBlocks.lean` runs `inflate_raw_ex`'s loop over the blocks
  and the whole function.
- `TranslatedAllocator.lean` states, as `Heap`, what the translated
  `core:allocator`'s records hold: the blocks from the heap's start to the
  frontier, each bin's free list, and the blocks `realloc` handed out.
  `TranslatedAllocatorHeap.lean` proves the record operations keep that state,
  word by word. `TranslatedAllocatorRun.lean` runs a bin's unlink, the carve of
  a free block and the hand-out of one. `TranslatedAllocatorAlloc.lean` runs
  `fl_allocate`, `TranslatedAllocatorFree.lean` runs `fl_free`, and
  `TranslatedAllocatorRealloc.lean` runs `realloc` over them, and
  `TranslatedInflateReserve.lean` runs `Output::reserve` where it grows the
  output's block, and `TranslatedInflateGrow.lean` states the output's block
  in the heap as the decoder's passes leave it. `TranslatedInflateNew.lean`
  runs `InflateState::new`, which hands out the table block.
- `TranslatedInflateCopy.lean` proves the runtime's copies between a GC array
  and linear memory copy every byte. `TranslatedInflateZlib.lean` runs
  `zlib_at`, the zlib header and trailer around `inflate_raw_ex`, and the whole
  `decompress` and `decode` from a fresh instance for any format whose member
  decoder is proved.
- `Wado/Step.lean` is `wado_step` and `wado_cases`, tactics that run a
  translation by rewriting each operation to its result and each decided `if`
  to its branch, splitting the goal where a branch stays undecided.
  `TranslatedStep.lean` holds their lemmas over the prelude's arrays and
  slices.
- `TranslatedUtf8.lean` proves `String::push` and `String::from_utf8_lossy`
  return without trapping, on strings and slices within a bound on their
  length, and that `from_utf8_lossy` returns UTF-8 bytes as they are.
- `TranslatedGzip.lean` runs `gzip_parse_header`, then `gzip_member_at`, the
  gzip header and trailer around `inflate_raw_ex`, `decompress` of every gzip
  member, and `decode` of the first.
- `TranslatedInflateRaw.lean` runs `decompress` and `decode` of a raw DEFLATE
  stream.
- `TranslatedGzipWrite.lean` runs `gzip_header_bytes`, the gzip header
  `gzip_compress` writes.
- `TranslatedBitWriter.lean` runs `bi_reverse` and `BitWriter`'s `new`,
  `write_bits`, `write_code` and `flush`, the compressor's bit output.
- `TranslatedMatcher.lean` runs `Matcher`'s `match_len` and `longest_match`,
  the compressor's search for back-references.
- `TranslatedTokens.lean` runs the four strategies' token loops,
  `literal_tokens`, `rle_tokens`, `fast_tokens` and `lazy_tokens`, and
  `Matcher`'s `insert` and `insert_run`.
- `TranslatedLz77.lean` runs `Matcher::of` and `lz77_tokens`, which picks the
  strategy's token loop for `deflate_lowered`.
- `TranslatedHuffman.lean` runs the pieces of `build_huffman_tree`, which
  gives the symbols their code lengths, starting with `sort_ranked`.
- `TranslatedHuffmanTree.lean` runs `huffman_parents` and `tree_depth`, and
  proves that the leaves of a full binary tree fill the Kraft sum.
- `TranslatedHuffmanLimit.lean` runs `limit_counts`, which moves codes between
  lengths of an oversubscribed code until its Kraft sum is exactly 1.
- `TranslatedHuffmanBuild.lean` runs `clamped_depths`, which clamps the tree's
  depths to `max_bits` and counts them, and `assign_lengths`, which hands the
  counts' lengths to the symbols.
- `TranslatedHuffmanLengths.lean` runs `build_huffman_tree`, which collects the
  used symbols and runs those pieces over them.
- `TranslatedHuffmanCodes.lean` runs `gen_huffman_codes`, which assigns the
  codes of those lengths.
- `TranslatedCodeTables.lean` runs the tables of length and distance rows that
  `write_tokens` reads.
- `TranslatedWriteTokens.lean` runs `write_tokens`, which writes a block's
  tokens and its end-of-block code.
- `TranslatedFixedBlock.lean` runs `write_fixed_block` and the fixed trees it
  writes with.
- `TranslatedStored.lean` runs `deflate_stored`, which writes the input as
  stored blocks.
- `TranslatedRle.lean` models the code length instructions
  `plan_dynamic_block` writes, and shows they describe exactly the lengths
  they were given.
- `TranslatedDynamicPlan.lean` runs `plan_dynamic_block`, which builds a
  dynamic block's codes and the header that sends them.
- `TranslatedDynamicBlock.lean` runs `write_dynamic_block`, which writes a
  dynamic block from such a plan.
- `TranslatedBlockFreqs.lean` runs `count_block_freqs`, which counts the
  symbols a block's tokens send.
- `TranslatedDeflateBlock.lean` runs `deflate_lowered` past its LZ77 pass,
  which writes the input as stored blocks, a fixed block or a dynamic block.
- `TranslatedHuffmanLowered.lean` runs `huffman_lowered`, which `Z_FIXED`
  takes: greedy matches written straight into one fixed block.
- `TranslatedDeflateLowered.lean` runs the whole of `deflate_lowered`: its
  contract, level 0, `Z_FIXED`, the empty input and the LZ77 path.
- `TranslatedZlibWrap.lean` proves `push_be<u32>` and `zlib_wrap`, which puts
  the zlib header and a checksum around the blocks.
- `TranslatedZlibCompress.lean` runs `zlib_compress` and `gzip_compress`:
  lowering, the checksum, `deflate_lowered` and the container around the
  blocks.
- `TranslatedCompress.lean` runs `compress` from a fresh instance, in each
  format.
- `TranslatedRoundTrip.lean` runs `compress` and then `decode` from a fresh
  instance, in each format.

### Running

`lean/mise.toml` installs Lean, so only work in this directory fetches it.
`lean-toolchain` names the same version for editors that go through
[elan](https://github.com/leanprover/elan). Run:

```sh
mise run lean-zlib-check [seed] [cases]
```

The task builds the oracle and has `core:zlib` write a corpus of `cases` random
inputs. Each input is compressed at a random format, level and strategy, then
damaged four ways. The oracle checks three things:

- `core:zlib`'s output decodes to its input.
- What `core:zlib`'s `decompress` and `decode` make of each damaged stream
  matches the decoder's: the same output and, for `decode`, the same bytes
  left, or a refusal from both.
- `core:zlib`'s checksums match the definitions.

Each disagreement is printed, and its stream is kept beside the corpus.

```sh
mise run lean-translate
```

This first writes the words Lean reads as tokens, which `wado lean` quotes in a
name, to `wado-compiler/src/lean_reserved_words.txt`. It then empties
`Translated/`, which `.gitignore` keeps out of the repository, and translates
into it the functions of `harness/loops.wado`, `harness/traps.wado`,
`harness/globals.wado` and `harness/cells.wado`, and `inflate`, `decode_list`,
`deflate`, `combine_adler32` and `combine_crc32` of `harness/zlib_entry.wado`,
and the tests of `harness/match_writes.wado`,
`harness/wide_int_patterns.wado` and `harness/loop_nest.wado`. Every `core:zlib` proof reads the translation
of `harness/zlib_entry.wado`, `Translated/Deflate.lean`. Last,
it builds every file `lakefile.toml` lists in the `Translated` library:
`TranslatedLoops.lean`, `TranslatedTraps.lean`, `TranslatedGlobals.lean`,
`TranslatedCells.lean` and `TranslatedDeflate.lean`, whose checks run the
translations on the same inputs as the Wado tests, and the proofs, which fail
to build if the translation stops matching them.

### What is proved

- The transcription of RFC 1951. `lengthRows_cover` and `distanceRows_cover`:
  the tables of section 3.2.5 cover lengths 3 to 258 and distances 1 to 32768,
  each once. `lengthRows_tight` and `distanceRows_tight`: every code's extra
  bits reach exactly its values, except length code 284's, whose 32nd value is
  no length. `rows_extra`: the Extra Bits columns follow their pattern, which
  with the two above fixes every row. `Canonical.rfc_example`,
  `Canonical.fixed_lit_codes` and `Canonical.fixed_dist_codes`: the code
  assignment reproduces the example of section 3.2.2, and the decoder's fixed
  codes are those section 3.2.6 lists. These use no axioms beyond `propext`.
- `Lz77.expand_of_explains`: tokens whose back-references are genuine expand to
  the input they explain. A back-reference is genuine when it reaches no further
  back than the start and copies bytes equal to the ones it replaces. This is
  the whole correctness argument for an encoder's match finder. The hash chains,
  lazy matching and levels only change the size of the output.
- `Canonical.decode_canonical` and `Canonical.decode_sound`: `Huffman.decode`
  reads the codes of section 3.2.2. On input that starts with a symbol's code,
  it returns that symbol and consumes the code's bits. Every symbol it returns
  is one whose code the input started with and holds whole, and it consumed
  exactly that code.
  The proofs use only Lean's standard axioms.
- `Encode.code_fits` and `Encode.decode_written`: lengths `Huffman.check`
  accepts give each symbol of length 1 to 15 a code that fits in that length.
  The code's bits (`codeBits`), written among any others and packed into
  bytes as section 3.1.1 says (`packBits`), are read back by `Huffman.decode`
  as the symbol, consuming exactly the code. The proofs use only Lean's
  standard axioms.
- `BlockWrite.codes_runs`: tokens written with codes of two tables of lengths
  that ask for no more codes than there are, followed by the end-of-block code,
  are read back by `codes`, given more fuel than there are tokens, and its
  output becomes what the tokens expand to (`Lz77.expandFrom`), where they
  expand. A literal needs a code for its byte; a copy needs codes for its
  length and distance symbols, a length from 3 to 258, and a distance from 1 to
  32768 within the window. `data_runs` states it with the
  fuel `blocks` gives `codes`.
- `BlockWrite.stored_runs`: a stored block of fewer than 65536 bytes, its
  padding, `LEN`, `NLEN` and bytes written from any bit position, is read back
  by `stored`, which appends the bytes.
- `BlockWrite.dynamicTables_reads`: a dynamic block's header (`Dyn`), its code
  lengths written with codes 0 to 18 of the code length code, is read back by
  `dynamicTables` as the two codes it describes. `Dyn.Ok` lists what it needs:
  every count in its range; instructions that each have a code, fit, and write
  exactly the lengths of both codes; a code for symbol 256; and complete codes,
  except that the distance code may be one one-bit code or none.
- `BlockWrite.inflate_stream`: a nonempty list of blocks (`stream`), stored,
  fixed or dynamic, `BFINAL` set on the last, each meeting `Block.Ok` for a
  32768-byte window, whose tokens expand, inflates to that expansion, a stored
  block's bytes counting as literals, and the stream ends where the blocks do.
  `inflate_explains` states it for tokens that explain an input
  (`Lz77.Explains`): the stream inflates to the input.
- `ContainerWrite.zlibAt_zlibBytes` and `gzipAt_gzipBytes`: a zlib stream
  (`zlibBytes`: CMF and FLG that pass section 2.3's checks, blocks, ADLER32)
  and a gzip member (`gzipBytes`: a well-formed header, blocks, CRC32 and
  ISIZE) are read back by `zlibAt` and `gzipAt`, whatever follows them. The
  blocks are those `inflate_stream` takes, with the zlib window CINFO's rather
  than 32768 bytes, and the trailer is computed from their expansion. The
  output is that expansion, and the stream ends after its trailer.
  `decode_zlibBytes` and `decode_gzipBytes` state it for `decode`, which also
  hands back the bytes after the stream. `zlibAt_whole`, `gzipAt_whole` and
  `rawAt_whole` state it for a stream that is the whole input, raw blocks with
  a window of 32768 bytes, and `reads_whole` turns that into what `decode` and
  `decompress` return. The proofs of these and of the `BlockWrite` entries use
  only Lean's standard axioms.
- `Fuel.decode_nofuel` and `Fuel.decompress_nofuel`: no input makes `decode` or
  `decompress` fail with `outOfFuel`, in any format. `codes`, `readLengths` and
  `blocks` each get at least one more unit of fuel than there are bits left,
  and each pass reads a bit before it recurses. A step that succeeds
  moves the position no earlier and shortens no output (`SafeAt`), so where
  the later blocks succeed, an output past `max` in one block stays past it. `Fuel.skip_enough` and
  `Fuel.members_enough`: the loops over a zero-terminated gzip field and over
  gzip members get more fuel than any input uses, so more fuel changes nothing.
  The proofs use only Lean's standard axioms.
- `crc32_eq_spec`: the table-driven CRC-32 the oracle runs equals the
  bit-at-a-time definition. `crcBit8_split` proves the step that makes a table
  possible: the eight bit steps of a byte split into those of its low byte and
  a shift, since `crcBit_xor` makes each step linear over XOR. The proofs use
  only Lean's standard axioms.
- `TranslatedAdler32.adler32_eq`: the translated SIMD `adler32` returns
  `Zlib.adler32` of its bytes and leaves memory as it was. Decompression's
  checksum check calls it, and so does compression. The theorem takes a
  `ListView` of fewer than 2^31 bytes, each written in linear memory at the
  view's address, a view not yet dropped, and fuel of a sixteenth of the bytes
  plus 2049. `checked_yields` states it for starting sums below 65521 and any
  offset and length the contract admits.

  The translation keeps three vectors, `sums`, `prefix_sums` and `weighted`,
  each of four 32-bit lanes. It adds up to 2048 blocks of 16 bytes into them,
  then folds them into the two sums once. `go_blocks` proves that the fold
  equals taking the bytes one at a time. `lanes_lt` proves that no lane
  reaches 2^31, so the signed lane extract reads each lane as it is. The proofs
  use only Lean's standard axioms.
- `TranslatedCrc32.crc32_eq`: the translated `crc32` returns `Zlib.crc32` of
  its bytes, and so by `crc32_eq_spec` the bit-at-a-time CRC-32, and leaves
  memory as it was. Its hypotheses are `adler32_eq`'s, with fuel past the
  larger of the length and 256. `checked_yields` states it for any starting
  CRC, offset and length the contract admits. The translation builds the table
  from the global `CRC_TABLE`'s initializer on each call, and `table_yields`
  proves each row is the eight bit steps of its index. The proofs use only
  Lean's standard axioms.
- `TranslatedAdler32Combine.adler32_combine_eq`: given `Zlib.adler32 x`,
  `Zlib.adler32 y` and the length of `y`, below 2^31, the translated
  `adler32_combine` returns `Zlib.adler32 (x ++ y)` and leaves memory as it
  was. `combine_yields` states what the translation computes from the four
  sums, and `go_raw_shift` that starting `y`'s sums from `x`'s adds `x`'s first
  sum to `y`'s second once per byte. The proofs use only Lean's standard
  axioms.
- `TranslatedCrc32Combine.crc32_combine_eq`: given `Zlib.crc32 x`,
  `Zlib.crc32 y` and the length of `y`, below 2^31, the translated
  `crc32_combine` returns `Zlib.crc32 (x ++ y)` and leaves memory as it was,
  with fuel past 32. `crc32_append` proves the CRC of `x ++ y` is `y`'s XOR
  `x`'s taken through a bit step for each bit of `y`. `times_yields` and
  `square_yields` prove the translation's 32-word matrices apply and compose
  those steps. The proofs use only Lean's standard axioms.
- `TranslatedInflateBits`: the translated `InflateState` holds `b` bits from
  bit `pos` of its input, least significant first, in `hold`, with `next` at
  the byte after them (`seek`). `need_bits_checked_yields`: `need_bits` pulls
  whole bytes until it holds `n` bits, or fails with `InvalidDeflateData`
  where the input ends first. `take_bits_yields` and
  `drop_to_byte_boundary_yields`: taking bits returns the next `n` and moves
  `pos` past them, and the boundary is where a stored block starts. `bits_run`:
  `Zlib.bits` returns the same `n` bits. The translations leave memory as it
  was. The proofs use only Lean's standard axioms.
- `TranslatedInflateTable.run_decode`: for a complete code whose shortest
  length fits the root, the model's table, after the main loop's last pass,
  holds, for any bits, the entry of the code they start with. A short code's
  entry is in the root table. A long code's root entry points to a sub-table,
  which holds the code's entry. How the decoder reads the entries is open
  work. `Codes.enough_lens` and `Codes.enough_dists` bound the entries used by
  852 and 598 under roots of 9 and 6 bits, the `ENOUGH_LENS` and
  `ENOUGH_DISTS` of `core:zlib`.
  `TranslatedInflateTableRun.pass_runs`: one pass of `passBody`, a copy of the
  translated loop body, moves its locals and the table in linear memory as
  `step` does. `TranslatedInflateTableLoop.main_loop_runs`: the whole loop
  writes `run`'s table. The proofs use only Lean's standard axioms.
- `TranslatedInflateTableMain.inflate_table_runs`: the translated
  `inflate_table` writes the table `run` holds after the last code, for the
  code sequence the counting sort gives (`blk`, `workArr`), and returns the
  root's bits and the end of the entries it used. It runs `passBody` as the
  main loop, so the proofs above are about the translation. It assumes the
  lengths form a complete code: at least one is nonzero, each is below 16, and
  the Kraft check leaves no code unused. It also assumes no more symbols than
  `codetype`'s table covers (19, 288 or 32), and that the call is one the
  decoder makes (`Caller`): its root, and a bound on the symbols or the longest
  length. `enough_ok` proves the root table and its sub-tables then fit in
  `enough`, the bound `inflate_table` asserts. The proof uses only Lean's
  standard axioms.
- `TranslatedInflateTableHuffman.table_decodes`: for such a code, any bits
  `b` start with the code of a symbol. The root entry at `b`'s first `root`
  bits holds that symbol's entry, or points to a sub-table entry that does. An
  entry's operation and value are the symbol's by `codetype` (`symEnt`). An
  input whose next bits are that code, and that holds them, makes
  `Huffman.decode` of `Huffman.ofLengths` return the symbol. The proof uses only Lean's standard axioms.
  `TranslatedInflateTableMain.tables_rows` pins every entry of the base and
  extra-bits tables `symEnt` reads to section 3.2.5's rows, `lengthRows` and
  `distanceRows`. It uses no axiom.
- `TranslatedInflateTableEdge`: what `inflate_table` does with lengths that
  form no complete code, and what the spec does with them.
  `inflate_table_empty`: with no lengths, both entries of a one-bit root table
  mark an invalid code; `empty_decodes`: `Huffman.decode` returns no symbol.
  `inflate_table_oversubscribed` and `inflate_table_incomplete`: lengths that
  ask for more codes than there are, or leave some unused, return -1 and write
  nothing, except for a distance code of one length-1 code.
  `inflate_table_one`: that code's table holds its entry at a 0 bit and an
  invalid code at a 1 bit; `one_decodes`: `Huffman.decode` reads the symbol
  from a 0 bit and none from a 1 bit. `check_ok_iff`: `Huffman.check` accepts
  exactly the lengths whose counts ask for no more codes than there are and
  leave none unused, or that form a distance code of one length-1 code. With the
  theorems above, of lengths not all zero these are the ones `inflate_table`
  builds a table for, under the bounds `inflate_table_runs` assumes. The check
  refuses lengths all zero, for which `inflate_table` builds the invalid-code
  table. The proofs use only
  Lean's standard axioms.
- `TranslatedInflateDecode.decode_yields`: over the table of a complete code
  (`Complete`, the assumptions of `inflate_table_runs`), the translated
  `InflateState::decode` does what `Huffman.decode` does. Where the spec reads
  a symbol, `decode` returns its entry (`decEnt`), with the bit position past
  its code, having pulled the bytes that code needs. Where the spec fails, the
  input ends before any code does, and `decode` fails with
  `InvalidDeflateData`. `match_unique`: under Kraft's inequality, no bits start
  with two codes, so the entry `decode` finds among the bits it holds is the
  spec's symbol. `decode` only reads memory. The proof uses only Lean's
  standard axioms.
- `TranslatedInflateDecode.ddecode_yields`, in `TranslatedInflateDist.lean`: over the distance table of a code
  that is complete, empty or of one length-1 code (`DistOk`), `decode` returns
  the spec's symbol where the spec reads one. Where the spec reads none, it
  fails or returns the invalid-code entry, which `inflate_codes` refuses.
  `dfast_decode` is the same for the lookup `inflate_fast` makes. The proofs use
  only Lean's standard axioms.
- `TranslatedInflateOutput`: the translated `Output` holds the spec's output
  in linear memory from its `start` (`Outs`). `literal_runs`: a literal below
  `max` appends the byte `emit` does. `copy_match_runs`: a match whose
  distance is at least 1 and within both the output and the window appends
  the bytes `copyBack` does, given the 15 bytes past the match that
  `SYMBOL_ROOM` reserves for the copy's last vector, and a length within
  `max`. Each of the three ways `copy_forward` copies, a byte, a
  word or a vector at a time, reads only bytes already written
  (`copyFwd_runs`). `copy_match_far`: a distance past the output's start or
  the window fails in both. `literal_full` and `copy_match_full`: output past
  `max` fails with `OutputExceedsMax`, which the spec has no counterpart of.
  The proofs use only Lean's standard axioms.
- `TranslatedInflateStored`: from a bit buffer of under 40 bits (`b < 40`, the
  most `assert state.bits == 0` allows), the translated `inflate_stored` does
  what `stored` does. `stored_ok`: where the spec appends a block within `max`,
  the translation copies the same bytes past the output from the input, into
  the block `reserve` leaves (`OutG`, below), and leaves the bit buffer empty
  at the spec's position. `stored_err`: where the
  spec fails, the translation fails before writing; where the spec's output
  passes `max`, it fails with `OutputExceedsMax`. The proofs use only Lean's
  standard axioms.
- `TranslatedInflateCodesRun.codes_runs`: over a complete literal/length code
  and a distance code that is complete, empty or of one length-1 code
  (`Codes`, `DistOk`), from a bit buffer of under 8 bits and an output
  in a block of the heap (`OutG`), the translated `inflate_codes` ends where
  the spec's `codes` does (`CodesPost`): with its bit position and output,
  within `max`, and again under 8 bits held. Otherwise it fails, and only where `ErrOk` allows: where the
  spec errs, or with `OutputExceedsMax` where the spec's output passes `max`.
  It fails with the state's table and an output in a block of the heap as they
  were (`Kept`), for the drops that follow. A spec run out of fuel constrains
  nothing. Each symbol's `reserve` may move
  the output to a bigger block (`TranslatedInflateGrow.pass_grows`), given
  room under 4 GiB for the block `SYMBOL_ROOM` past an output of `M` bytes
  grows to (`Room`: `base + 8 * (M + 273) + 1024`, with `M = min max Lc`),
  and a frame that reads
  only blocks apart from the output's, in a memory no smaller (`Supported`,
  which the input's bytes meet: `holds_supported`). `base` is the allocator's
  frontier before the output's first growth, past the input and the tables.
  `Lc` bounds every output the spec's run passes through (`CapOk`): its end
  where it succeeds, or else 258 bytes, a symbol's most, per bit of input.
  The output never holds more than 258 bytes per bit read (`Rel`), so either
  bound covers it. `OutG` bounds the frontier by `base`, twice the
  block and 32 bytes for each growth, each at least doubling the block, so
  that room suffices however many times the block grows.
  `slow_pass` and `fast_pass` read one symbol each, from a block with room
  for it. `inflate_fast`'s refill ORs a word over bits it already holds, which the input agrees with
  (`lsb_or_overlap`), so its buffer holds the next 64 bits. The proofs use
  only Lean's standard axioms.
- `TranslatedInflateDynamic.dyn_reaches`: from a fitting bit buffer of under
  8 bits, a lengths array of 320 entries and a work array of 288, an empty
  table area of 1450 entries whose frame keeps the input in memory, and fuel
  past `data.size * 8 + 2 ^ 16`, the translated `read_dynamic_tables` ends as
  the spec's `dynamicTables` does (`DynPost`). Where the spec errs, it fails,
  at a cursor not stated, with the state's table and the frame kept.
  Otherwise it reaches the spec's bit position, under 8 bits held, and leaves
  the spec's two codes: the literal/length table complete at the area's
  start, and the distance table after it (`DistTab`). That table is of a code
  complete, empty or of one length-1 code (`DistOk`), with the entries and
  the root bits `inflate_table` builds for it. The proof uses only Lean's
  standard axioms.
- `TranslatedInflateDynamic.fixed_reaches`: from a table area of 1450 entries
  whose writes keep its frame (`Framed`), the translated `load_fixed_tables`
  leaves complete codes of the lengths it stores (`FixPost`): the
  literal/length table at the area's start and the distance table after it.
  `litLa_lens` and `distLa_lens` state that those lengths are section
  3.2.6's, `fixedLitLengths` and `fixedDistLengths`. The proofs use only
  Lean's standard axioms.
- `TranslatedInflateNew.new_ok`: on a heap (`Heap`), given fuel past
  `bs.length + 33` and 5800, and room for the table block under 4 GiB
  (`fr + wide 5800 < 2^32`), the translated `InflateState::new` hands out one
  block of 5800 bytes, apart from every other, and keeps `Heap`, the cells,
  every global but the heap's offset, and the bytes outside the block. The
  proof uses only Lean's standard axioms.
- `TranslatedInflateCopy.to_memory_runs`: `gc_array_to_memory` writes the
  bytes a GC array holds from `src` to linear memory at `P`, for
  `src + n < 2^30` and `P + n < 2^32`. `to_list_yields`:
  `memory_to_byte_list` makes a `List<u8>` of the `n` bytes memory holds at
  `P`, for `n < 2^30`, and leaves memory as it was. Both need fuel past `n`.
  The proofs use only Lean's standard axioms.
- `TranslatedInflateBlocks.raw_runs`: from an output in a block of the heap
  (`OutG`), the input's bytes in a block of their own and a `start` within
  them, the translated `inflate_raw_ex` decodes the blocks from byte `start`
  as the spec's `blocks` does (`RawPost`). It returns the number of bytes
  from `start` through the final block's last byte, `(pos + 7) / 8 - start`
  for the spec's end `pos`, and the spec's output, within `max`. Otherwise it
  fails, and only where `ErrOk` allows. Either way it drops the table block
  `InflateState::new` hands out (`OutG.new`), and the frontier bound `base`
  grows by `wide 5800`. The statement does not say the heap no longer holds
  that block. The bit buffer holds under 8 bits between
  blocks, which is what makes the count whole bytes: `inflate_fast` hands back
  whole bytes, and the slow path pulls one at a time. Besides `Room` at
  `base + wide 5800`, it needs room for the table block beside an output block
  of `B0` bytes (`base + 2 * B0 + 1024 + wide 5800 < 2^32`). The proof uses
  only Lean's standard axioms.
- `TranslatedInflateZlib.decompress_eq`: run after `init` from a fresh
  instance, the translated `decompress` of a zlib stream returns what
  `Zlib.decompress .zlib` returns, as a `ByteList` of the same bytes. Where
  the spec's output passes `max_output`, it returns `OutputExceedsMax`; where
  the spec errs, it returns an error. It needs an input under 2^30 bytes
  (`Rep`), a `max_output` of at most `i32::MAX`, fuel past
  `2^30 + data.size * 8`, and the input and eight bytes per byte of output to
  fit under 4 GiB with 64 KiB to spare
  (`data.size + 8 * min mx (peak data) + 2^16 < 2^32`). `peak data` is the
  output of `zlibAt` where it succeeds, and 2064 bytes per byte of input where
  it fails. So under the default `max_output` of `i32::MAX`, it covers a
  stream `zlibAt` decodes to under about 2^29 bytes, and an input of under
  about 2^18 bytes on which `zlibAt` fails. `Output::new` keeps a `max` 273 below
  `i32::MAX` (`clampMax`), which no output that fits reaches. It states
  nothing of the heap it leaves. `zlib_at_reaches` states the same of
  `zlib_at` from an output in a block of the heap (`ZPost`). `decompress_eq`
  is an instance of `decompress_of`, which takes the spec's result before the
  check for trailing data and what `decode_at` and the loop over the members
  after it reach for it (`Cont`). The proofs use only Lean's standard axioms.
- `TranslatedInflateRaw.decompress_raw_eq`: `decompress_eq` for a raw DEFLATE
  stream, against `Zlib.decompress .raw`, with `peakOf (rawAt data 0) data` in
  place of `peak data`. On an empty input `inflate_raw_ex` takes the table
  block before it fails, so `decompress_of` lets `decode_at` there change the
  heap (`raw_empty`).
- `TranslatedInflateZlib.decode_zlib_eq`,
  `TranslatedInflateRaw.decode_raw_eq` and `TranslatedGzip.decode_gzip_eq`:
  run after `init` from a fresh instance, the translated `decode` returns what
  `Zlib.decode` returns, as `Decodes` states: the output as a `ByteList` of the
  same bytes, and the input after the stream as a view of the input's last
  bytes. Past `max_output` it returns `OutputExceedsMax`, and where the spec
  errs, an error. The header is none for zlib and raw. For gzip its fields are
  those of the spec's `gzipHeader` (`GzipHeaderOf`, `HeaderAgrees`): FTEXT,
  FHCRC, MTIME, OS and the extra field's bytes, and the bytes of FNAME and
  FCOMMENT where they are UTF-8 (`TextAgrees`). Each needs what its
  `decompress` counterpart needs, the output bounded by the first stream's
  alone. `decode_of` and `decompress_of` take the same premises, as
  definitions: `FirstReaches` states what `decode_at` reaches for the first
  stream (`DPost`), and `EmptyFails` what it does on an empty input.
  `decode_started` runs `decode` from any heap on which the input is copied
  and the output allocated as from a fresh instance (`Started`), and
  `decode_from` from `start` whose `realloc` does what a heap's does
  (`ReallocsAs`), with room on that heap below 4 GiB for the input, the output
  and the tables, so a nonempty input decodes there as `decode_of` states.
- `TranslatedGzip.decompress_gzip_eq`: `decompress_eq` for a gzip input of any
  number of members, against `Zlib.decompress .gzip`, as another instance of
  `decompress_of`. It needs `4 * data.size + 8 < 2^30`, fuel past
  `2^31 + data.size * 8`, and room for 5824 more bytes of heap for each
  member after the first that `gzTail` counts
  (`data.size + 5824 * (gzTail data).1 + 8 * min mx (gzTail data).2 + 2^16 < 2^32`).
  That is an allowance, not what `decompress` takes: each member's blocks are
  freed, but the proof does not show the allocator hands them out again, and a
  member that fails before it allocates is counted too. `gzTail` also bounds
  the output while a member decodes. `member_step` states one pass of the loop over them
  (`MInv`). `gzip_member_reaches` states that `gzip_member_at` decodes the
  member at any `start` within the input as `gzipAt` does, onto an output that
  holds `pre` (`GPost`), with a header whose fields agree with `gzipHeader`'s
  (`HeaderAgrees`).
  `parse_header_ok` states that `gzip_parse_header` leaves memory as it was
  and ends where `gzipHeaderEnd` does, or with both past the input, and that
  where `gzipHeader` reads a header, the fields it returns agree with it
  (`HeaderRes`). The proofs use only Lean's standard axioms.
- `TranslatedGzipWrite.gzip_header_bytes_reads_back`: the translated
  `gzip_header_bytes` returns bytes from which `gzipHeader`, followed by
  anything, reads back the `GzipHeader` it was given (`specOf`, whose optional
  fields hold Wado's bytes, and `HeaderAgrees`), and ends where those bytes
  end. It needs OS
  below 256, an extra field under 65536 bytes, no zero byte in FNAME or
  FCOMMENT, the three fields under `2^27` bytes together, fuel past `2^28`,
  and room for the header under 4 GiB. It leaves the blocks handed out as they
  were: the copy FHCRC's CRC-32 reads is freed. `Zlib.gzipHeader_headerBytes`
  states the same of the spec's writer, `headerBytes`. The proofs use only
  Lean's standard axioms.
- `TranslatedBitWriter.write_bits_ok`: a translated `BitWriter` holds a list
  of bits (`Holds`): the whole bytes before its last fewer than 32 bits in its
  output, as `packBits` packs them, and those bits in `buf`. `new_ok` holds
  none. `write_bits` of a value below `2^count`, with `count` at most 32,
  holds them followed by `lsbBits value count`; `write_code_ok` states the
  same of an entry of a length up to 16, laid out as `enc_pack_ok` states
  `enc_pack` lays it out. `write_huffman_ok` composes them as
  `gen_huffman_codes` and `write_code` do: `enc_pack` of `bi_reverse` of a
  code, written, appends the code's bits most significant first.
  `flush_ok` leaves an output of `packBits` of the bits and an empty buffer,
  and `flush_holds` states that the writer then holds them padded to a byte
  (`padBits`), as `align_runs` skips them. All but `new` need fewer than
  `2^31` bits and fuel past 4. `bi_reverse_ok`: `bi_reverse` of a code and a
  length from 1 to 32, with fuel past 32, is the value of the code's low bits,
  most significant first (`msbBits`), and `BlockWrite.lsbBits_msbBits` states
  that written as that many bits it is those bits. The proofs use only Lean's
  standard axioms.
- `TranslatedMatcher.match_len_ok`: `match_len` of positions `a` and `b` and a
  cap `m`, over bytes held from below both to 15 past each plus `m`, with
  `m + 16 ≤ 2^31` and fuel past `m`, returns the length of their common run
  capped at `m` (`Run`). `longest_match_ok`: `longest_match` at `pos` over a
  matcher whose bytes are the input and 16 more, and whose hash tables hold
  any words at all (`Tables`) but hold one in every `prev` slot, returns either the length it was given and
  distance 0, or a longer match of at least 3 bytes and at most
  `min (len - pos) 258` whose bytes repeat those its distance, from 1 to 32768
  and at most `pos`, points back to (`Found`, `BackRef`). It needs the input
  under `2^31 - 16` bytes, `pos` within it, a word in the head table at `h`,
  `best`, `max_chain` and `nice_length` under `2^31`, and fuel past
  `max_chain` and 258. The proofs use only Lean's standard axioms.
- `TranslatedTokens.literal_tokens_ok` and `rle_tokens_ok`: over the first `n`
  bytes of an array under `2^28` bytes, with fuel past `n` (and past 259 for
  RLE), each returns tokens, packed as `token_pack` packs them, that explain
  those bytes (`Lz77.Explains`) with every copy 3 to 258 bytes long and at most
  32768 back (`Explained`, `BlockWrite.FixedOk`), and leaves memory as it was.
  `fast_tokens_ok` and `lazy_tokens_ok`: over a matcher whose bytes are the
  input and 16 more, and whose hash tables lie apart from them and from each
  other (`Apart`) and hold a word, any word, in every slot, all three in blocks
  a heap with its frontier below 2 GiB has handed out (`MT`, `InHeap`), each
  returns such tokens and the matcher as it was, with memory again as `MT`
  says. They need the input under `2^28 - 16` bytes, `max_chain` and
  `nice_length` under `2^31`, and fuel past the input's length, `max_chain`
  and 258. The proofs use only Lean's standard axioms.
- `TranslatedLz77.of_ok`: `Matcher::of`, over a heap holding the input in a
  block it handed out, builds a matcher whose two tables lie apart from every
  block handed out before and from each other (`Apart`), every slot holding -1
  (`Words`), as `MT` takes them. It needs room for both tables under 2 GiB,
  which `InHeap` keeps for what runs after the matcher, and
  fuel past `2^27 + 33`. `lz77_tokens_ok`: `lz77_tokens`, given such a heap
  holding the input and 16 more bytes in the array it takes, returns tokens
  that explain the input (`Explained`) whatever the strategy, and leaves a
  heap (`Heap`) with its frontier below 2 GiB. It needs what `of_ok` and
  `lazy_tokens_ok` need. The proofs use only Lean's standard axioms.
- `TranslatedLz77.lower_padded_ok`: `lower_padded`, run from `mem0` whose
  `realloc` does what a heap's does (`ReallocsAs`: the heap itself, or a fresh
  instance and `started`), over an input held as a `ByteArray` (`Rep`), hands
  out a new block apart from every block the heap handed out before, holding
  the input and 16 zero bytes (`padded`), and leaves a heap. It needs room for
  the block under 4 GiB and fuel past the input's length and the heap's block
  count plus 33. `lowered_tokens_ok`: `lz77_tokens` on what `lower_padded`
  returns gives tokens that explain the
  input, with the input and its padding under `2^28` bytes and what
  `lz77_tokens_ok` needs besides. The proofs use only Lean's standard axioms.
- `TranslatedHuffman.sort_ranked_ok`: `sort_ranked`, over a list of under
  `2^30` rows and with fuel past its length, returns a permutation of the rows
  (`List.Perm`). The proof uses only Lean's standard axioms.
- `TranslatedHuffmanTree.huffman_parents_ok`: `huffman_parents`, over
  `n ≥ 2` leaves naming distinct symbols below `S` (`Leaves`), with `n ≤ S`,
  `S < 2^28` and fuel past `n`, returns parents that make one full binary tree
  of the leaves and `n - 1` merged nodes (`Forest`). `huffman_depths`: with
  fuel past `2 * S + 1`, `tree_depth` reads each leaf's depth off that tree,
  between 1 and `n - 1`, and the depths fill the Kraft sum exactly:
  `Σ 2^(N - depth) = 2^N` for any `N ≥ n`. The proofs use only Lean's standard
  axioms.
- `TranslatedHuffmanLimit.limit_counts_ok`: `limit_counts`, over the counts of
  `n` codes of lengths 1 to `m` whose Kraft sum is `K`, in units of `2^-m`,
  ends with counts of as many codes whose Kraft sum is exactly `2^m`, and keeps
  the count of length 0. It needs `1 ≤ m ≤ 15`, `n * 2^m < 2^30`, `n ≤ 2^m`,
  `2^m ≤ K`, and either `K ≤ 2^m` or `K` less than `2^m` plus the count of
  length `m`, with fuel past `K + m + 2`. The proof uses only Lean's standard
  axioms.
- `TranslatedHuffmanBuild.clamped_depths_ok`: `clamped_depths`, over `n`
  leaves whose depths `tree_depth` reads, each below `2^30`, with `n < 2^28`,
  `m < 2^29` and fuel past `n`, returns the counts of the depths clamped to `m`
  and the leaves paired with them. `clamped_counts`: for `1 ≤ m ≤ N`, when the
  depths are at least 1 and fill the Kraft sum `2^N` exactly, the clamped
  counts hold `n` codes, none of length 0, with the Kraft sum
  `limit_counts_ok` takes. `assign_lengths_ok`: `assign_lengths`, over counts
  of `n` codes up to `m < 2^8`, such as `limit_counts` leaves, `n` ranked rows
  naming distinct symbols below `S < 2^30`, a lengths list holding 0 for each
  of the `S` symbols and fuel past `m + n`, hands the ranks in order the
  lengths the counts give, rank `k` the length `b` whose codes, after every
  shorter one, cover `k` (`InBand`), and leaves every other symbol at 0
  (`Assigned`). `assigned_kraft`: when the counts fill the Kraft sum exactly,
  so do the lengths handed to the ranks, one term per rank. The proofs use
  only Lean's standard axioms.
- `TranslatedHuffmanLengths.build_huffman_tree_ok`: `build_huffman_tree`, over
  the frequencies of `S` symbols in a list of at least `S` entries, each below
  `2^31` and at least one nonzero, with `1 ≤ m ≤ 15`,
  `S ≤ 2^m`, `S * 2^m < 2^30` and fuel past `S * 2^m + 2 * S + m + 3`,
  returns lengths that give every symbol of nonzero frequency a length from 1
  to `m` and every other symbol 0. Over two or more such symbols, the lengths
  fill the Kraft sum exactly: `Σ 2^(m - length) = 2^m`; over one, its length is
  1. The proof uses only Lean's standard axioms.
- `TranslatedHuffmanCodes.gen_huffman_codes_ok`: `gen_huffman_codes`, over the
  lengths of `S < 2^28` symbols, none past `m` with `1 ≤ m ≤ 15`, that
  `Huffman.check` does not call oversubscribed, with fuel past `S + m + 40`,
  stores for each symbol
  with a length its code of section 3.2.2 (`Canonical.code`), bits reversed and
  packed with the length, and 0 for the rest (`treeCode`). `kraft_left`:
  lengths whose Kraft sum is exactly 1 leave `Huffman.left` at 0, so
  `Huffman.check` accepts them. The proofs use only Lean's standard axioms.
- `TranslatedCodeTables.length_codes_ok` and `dist_codes_ok`:
  `build_length_codes` and `build_dist_codes`, with fuel of at least 300, build
  tables whose entry for a length from 3 to 258 is its row of `lengthRows`
  (`lenL_row`). `dist_code_ok`: `dist_code`, over that distance table, gives a
  distance from 1 to 32768 its row of `distanceRows`. `global_bind`, with
  `length_extra`, `length_base`, `dist_extra` and `dist_base`: the global tables
  hold the rows' `extra` and `low` fields. The proofs use only Lean's standard
  axioms.
- `TranslatedWriteTokens.write_tokens_ok`: `write_tokens`, over fewer than
  `2^28` packed tokens that each have codes (`TokenOk`), trees
  `gen_huffman_codes` filled (`treeCode`) with a code for 256, and fuel past the
  token count plus 5, writes `blockData`: each token's bits, then the
  end-of-block code. The bits written before and these stay under `2^31`. The
  proof uses only Lean's standard axioms.
- `TranslatedFixedBlock.write_fixed_block_ok`: `write_fixed_block`, over fewer
  than `2^28` packed tokens the fixed codes can write (`FixedOk`), the trees
  `build_fixed_ltree` and `build_fixed_dtree` build (`fixed_ltree_ok`,
  `fixed_dtree_ok`), and fuel past the token count plus 5, writes a final fixed
  block (`fixedBlock true`). The bits written before and the block stay under
  `2^31`. The encoder's distance code has 30 symbols where section 3.2.6 has
  32, and `dist_code_eq` shows the 30 have the same codes. The proofs use only
  Lean's standard axioms.
- `TranslatedStored.deflate_stored_ok`: `deflate_stored`, over an input of
  `n < 2^27` bytes with fuel past `n / 65535 + 3`, returns the bytes of stored
  blocks of its pieces (`chunks`), the last one final. The pieces are under
  65536 bytes each (`chunks_short`) and make up the input (`chunks_flatten`).
  `stored_stream` shows those bytes are the bits `stream` writes for the
  blocks. The proofs use only Lean's standard axioms.
- `TranslatedRle.rle_opsOk`: the instructions `rleOps` writes for lengths below
  16 describe exactly those lengths (`OpsOk`), wherever the code length code
  has a code for each symbol they use. `rle_two` shows they use at least two
  symbols when there are at least four lengths and one is not zero. The proofs
  use only Lean's standard axioms.
- `TranslatedDynamicPlan.plan_dynamic_block_ok`: `plan_dynamic_block`, over
  literal/length frequencies below `2^30` that use symbol 256 and at least one
  other, and distance frequencies below `2^30`, with fuel past `10^7`, returns
  a plan (`PlanOk`) whose header `dynamicTables` reads back (`Dyn.Ok`). The
  plan's trees hold the codes of that header's lengths, and its `rle` and
  `rle_extra` hold the header's code length instructions. The proof uses only
  Lean's standard axioms.
- `TranslatedDynamicBlock.write_dynamic_block_ok`: `write_dynamic_block`, over
  a plan for header `d` (`PlanFor`) and packed tokens whose symbols the plan's
  frequencies count (`FreqOk`), writes a final dynamic block
  (`dynamicBlock true d ts`). It needs fewer than `2^28` tokens, fewer than
  `2^31` bits counting both those already written and the block's, and fuel
  past the token count plus 400. The plan's trees cover all 286 literal/length
  and 30 distance symbols, and `codeBits_trunc` shows a symbol's code is the
  same over the header's fewer lengths. The proof uses only Lean's standard
  axioms.
- `TranslatedBlockFreqs.count_block_freqs_ok`: `count_block_freqs`, over fewer
  than `2^28` packed tokens whose copies are in range (`FixedOk 32768`), with
  fuel past the token count plus 5, returns how often they send each
  literal/length symbol, with one end-of-block code (`freqL`), and each
  distance symbol (`freqD`). `freq_ok` shows every symbol a token
  sends is counted (`FreqOk`). The proofs use only Lean's standard axioms.
- `TranslatedDeflateBlock.deflate_lowered_block`: the body of `deflate_lowered`
  past its contract check (`deflate_lowered$unchecked`), at a level other than
  0 and a strategy other than `Z_FIXED`, over a nonempty input below `2^26`
  bytes whose LZ77 pass returned tokens that explain it, with fuel past `10^8`,
  returns the bytes of blocks (`packBits (stream 0 bs)`), at most 19 bits a
  byte of the input and `2^13` more, that each can be read back
  (`Block.Ok 32768`) and whose tokens expand to the input (`Inflates`), and
  leaves memory as the LZ77 pass left it.
  Whichever of stored, fixed or dynamic it picks, the blocks meet that. It
  takes what `get_deflate_config` returns for the level as a hypothesis
  (`hcfg`), which only levels 1 to 9 meet. `deflate_stored_inflates` shows the
  stored blocks of an input below `2^27 - 2^15` bytes inflate to it, and
  `tokensBits_length` that the tokens explaining an input take at most 19 bits
  a byte. The proofs use only Lean's standard axioms.
- `TranslatedDeflateLowered.deflate_lowered_ok`: `deflate_lowered`, at a level
  from 0 to 9 and any strategy, over an input below `2^26` bytes that
  `lower_padded` left in a block the heap owns, with room for the LZ77 tables
  under 2 GiB and fuel past `2^28`, returns blocks that inflate to the input
  (`Inflates`) and leaves a heap with the upper 2 GiB free. Level 0, `Z_FIXED`
  (4) and the empty input take their own paths, and the contract on the
  lowered length holds. `deflate_config_ok` shows what `get_deflate_config`
  returns at levels 1 to 9 is within what `lz77_tokens_ok` takes. The proofs
  use only Lean's standard axioms.
- `TranslatedHuffmanLowered.huffman_lowered_ok`: the body of `huffman_lowered`
  past its contract check (`huffman_lowered$unchecked`), the path `Z_FIXED`
  takes, over the same input, with room for its two 128 KiB tables under 2 GiB
  and fuel past `2^28`, returns blocks that inflate to the input (`Inflates`)
  and leaves a heap with the upper 2 GiB free. The proof uses only Lean's
  standard axioms.
- `TranslatedZlibWrap.zlib_wrap_ok`: `zlib_wrap`, at any level, over fewer than
  `2^28 - 6` bytes, with fuel past 4, returns CMF 120, an FLG that
  `ZlibHeaderOk` accepts and whose FLEVEL is the level's (`flevel`), the bytes
  it was given, then the checksum most significant byte first (`be32`). It
  takes any checksum; `zlib_compress` is what passes the input's `adler32`.
  The proof uses only Lean's standard axioms.
- `TranslatedZlibCompress.zlib_compress_ok`: `zlib_compress`, at a level from 0
  to 9 and any strategy, over an input below `2^26` bytes, run from `mem0`
  whose `realloc` does what a heap's does (`ReallocsAs`), with room on that
  heap below 2 GiB for its lowered copy and two 128 KiB blocks, returns one
  zlib stream that `zlibAt` reads back, whole, into the input, and leaves a
  heap whose free pointer is below `2^31 + 2^28` (`RoomyHeap`).
  `gzip_compress_ok`: `gzip_compress`, under the same conditions and with a
  header `gzip_header_bytes_reads_back` takes whose optional fields hold under
  `2^26` bytes, returns one gzip member below `2^28 - 2^24` bytes that `gzipAt`
  reads back, whole, into the input and from which `gzipHeader` reads that
  header back (`specOf`), and leaves such a heap. The proofs use only Lean's
  standard axioms.
- `TranslatedCompress.compress_raw_ok`, `compress_zlib_ok` and
  `compress_gzip_ok`: run after `init` from a fresh instance, `compress`, at a
  level from 0 to 9 and any strategy, over an input below `2^26` bytes and with
  fuel past `2^28`, returns one stream of that format that `decodeAt` reads
  back, whole, into the input, and leaves a `RoomyHeap`, or for raw the fresh
  instance as it was. For gzip, under a header as `gzip_compress_ok` takes it,
  `gzipHeader` reads that header back. `deflate_raw_ok` states the raw format's
  blocks under the conditions `zlib_compress_ok` takes, and leaves `mem0` as it
  was or a `RoomyHeap`. The proofs use only Lean's standard axioms.
- `TranslatedRoundTrip.round_trip_raw`, `round_trip_zlib` and
  `round_trip_gzip`: run after `init` from a fresh instance, `compress`, at a
  level from 0 to 9 and any strategy, over an input below `2^26` bytes, then
  `decode` of what it returned, with a `max_output` from the input's length to
  below `2^31` and fuel past `2^34`, returns the input with nothing after it
  (`ReadsBack`). The header is none for raw and zlib, and for gzip, under a
  header as `gzip_compress_ok` takes it, one that agrees with the spec's reading
  of the header written (`HeaderAgrees`). Where its name and comment are UTF-8,
  `holds_of_agrees` turns that into the fields `compress` was given
  (`HeaderHolds`); `decode` replaces bytes that are not.
  `decode_left` runs `decode` on the memory `compress`
  leaves: a `RoomyHeap` through `decode_from`, the fresh instance through
  `decode_started`. The proofs use only Lean's standard axioms.
- `TranslatedUtf8.from_utf8_lossy_ok`: the translated
  `String::from_utf8_lossy` of a slice that ends at `b` in its array, with
  `4 * b + 8 < 2^30` and fuel past `b + 4`, returns and leaves memory as it
  was. `from_utf8_lossy_valid`: on bytes from `a` to `b` that are UTF-8
  (`Utf8.Valid`), with `b + 4 < 2^31` and fuel past `b - a`, it returns a
  string of those bytes. The proofs use only Lean's standard axioms.
- `Utf8.charLen_encode` and `charLen_sound`: the UTF-8 grammar of RFC 3629
  section 4 (`charLen`) accepts exactly the octets section 3's table encodes a
  character number with (`encode`), for each character number up to U+10FFFF
  but the surrogates (`Scalar`). The proofs use only Lean's standard axioms.
- `TranslatedAllocatorRealloc`: `realloc` over the translated allocator keeps
  `Heap`. `realloc_alloc_ok`: from nothing, `n` bytes with `0 < n < 2^31`,
  given fuel past `bs.length + 33` and room for the rounded block under 4 GiB
  (`fr + wide n < 2^32`, where `wide n` adds the tags and rounds to 16 bytes),
  are handed out unwritten, within memory and apart from every block handed
  out. `realloc_free_ok`: a block handed out is given back, its bytes
  unwritten. Each keeps the bytes and written flags of every other block
  handed out (`KeepsOthers`), the cells and the other globals. A
  `realloc` that resizes a block is not covered; `core:zlib` calls none.
  `started_heap` and `realloc_first`: the first `realloc` from the memory a
  module starts with runs from a state `Heap` holds of. `allocate_ok` and
  `free_ok` state the same of `fl_allocate` and `fl_free` over the words. The
  proofs use only Lean's standard axioms.
- `TranslatedInflateReserve.reserve_grows`: where the output's array of `cap`
  bytes, in a block of `B` bytes handed out or empty at address 0, as
  `Output::new` leaves it (`Owns`), lacks the `n` bytes asked for
  past its length `L`, `reserve` lengthens it to `reserveLen` (at least
  `L + n`), within a block of the heap that holds the array's `cap` bytes, and
  `Heap` holds after. Where the old block lacks that length, `grown` hands out
  a block (`grownSize`), copies the array into it and gives the old one back
  (`lengthen_grows`), given room for that block under 4 GiB
  (`fr + wide (grownSize …) < 2^32`). Every other block handed out stays,
  apart from the array's block, with its bytes and written flags, and so do
  the cells and the other globals. The proofs use only Lean's standard axioms.

### Choices the RFCs leave to a decoder

The RFCs fix the output of every conforming stream. RFC 1952 section 2.3.1.2
lets a decoder decide whether to check some fields of a gzip member. The last
row is no such choice: RFC 1952 names FNAME and FCOMMENT ISO 8859-1, and
`core:zlib` reads them as UTF-8 only.

| Field                           | Decoder here | `core:zlib`           |
| ------------------------------- | ------------ | --------------------- |
| The header CRC                  | not checked  | not checked           |
| The subfields of an extra field | not checked  | not checked           |
| The trailer's CRC32 and ISIZE   | checked      | checked               |
| FNAME and FCOMMENT              | bytes kept   | UTF-8, not ISO 8859-1 |

Two streams zlib 1.3.1 decodes conform to no reading of the RFCs, and both
decoders refuse them. One is an incomplete literal/length code: RFC 1951
section 3.2.7 allows an incomplete code only where "only one distance code is
used". The other is a zlib match reaching past the window CINFO declares, since
RFC 1950 makes CINFO the window's size.

Bytes after a stream are not a choice either side makes: `decompress` refuses
them, and `decode` hands them back to the caller.

### Speed

`mise run lean-zlib-check 2 1000` on 10.2 MB of input:

| Measure                     | Rate     |
| --------------------------- | -------- |
| `core:zlib` deflate, `-O2`  | 26 MB/s  |
| `core:zlib` inflate, `-O2`  | 225 MB/s |
| Lean decoder (spec) inflate | 27 MB/s  |
| Lean Adler-32 and CRC-32    | 140 MB/s |

The two habits [AGENTS.md](./AGENTS.md#speed-of-compiled-code) lists slowed
the Lean decoder by a factor of three.

### Roadmap

The goal is that the translated `decode` inverts the translated `compress`.
For every input below `2^26` bytes, every format, level and strategy, and every
gzip header the setters of `GzipHeader` accept whose optional fields hold under
`2^26` bytes, `decode` of what `compress` writes returns the input with nothing
after it, and for gzip the header `compress` was given.

The bound is the proofs', not `core:zlib`'s. At up to 19 bits a byte, such an input keeps a block below the
`2^31` bits the `BitWriter` proofs count in, and below the `2^28` bytes of
`List<u8>` that `push_ok` is proved for. Lifting it means counting in wider numbers
through every proof that carries those counts. `core:zlib`'s own bit counts do
not wrap: it prices a block in `i64`, and `BitWriter` holds fewer than 32
unwritten bits.

#### Toward the goal

- [x] The round trip, from a fresh instance: `compress`, then `decode` on the
  heap `compress` leaves, over an input below `2^26` bytes
- [x] The translation holds `compress` whole, its format, strategy and gzip
  header taken as arguments, so it holds what the goal states
- [x] The decoder: the translated `decode` and `decompress` equal the spec's
  for every format (under Done)
- [x] The gzip header: the spec reads a member's header fields as RFC 1952
  section 2.3 lays them out (`FTEXT`, `MTIME`, `OS`, `FEXTRA`, `FNAME`,
  `FCOMMENT` and `FHCRC`), and `decode_gzip_eq` states that `Decoded.header`
  holds them
  - [x] Spec: the fields of a header, read from the bytes
    `gzipHeaderEnd` skips
  - [x] `gzip_parse_header` returns those fields, in the `GzipHeader` it builds,
    and `decode_gzip_eq` states that `Decoded.header` holds them
  - [x] `gzip_header_bytes` writes a header from which the spec reads back the
    `GzipHeader` it was given
- [x] The encoder, in the spec: what a block writer must write for `blocks`
  to inflate it to what its tokens expand to
  - [x] `Lz77.expand_of_explains`: genuine back-references expand to the input
    they explain
  - [x] Prove that lengths `Huffman.check` accepts give every symbol of length
    1 to 15 a code that fits in that length, so `decode_canonical` covers every
    such symbol (the encoder side of Huffman)
  - [x] Writing a symbol's canonical code, then reading it with
    `Huffman.decode`, returns the symbol
  - [x] A stored, a fixed and a dynamic block that write tokens inflate by
    `blocks` to what the tokens expand to, and `dynamicTables` reads a dynamic
    block's header as the codes of its code lengths (codes 16, 17 and 18
    included)
  - [x] The zlib and gzip wrappers around blocks are read back by `zlibAt` and
    `gzipAt`
- [x] The translated encoder runs the spec's
  - [x] `BitWriter` and `bi_reverse` write the bits the spec's bit reader reads
  - [x] `Matcher`'s hash chains, `longest_match` and lazy matching emit only
    genuine back-references
    - [x] `match_len` returns the common run, and `longest_match` the length
      it was given or a genuine longer back-reference, whatever the hash
      chains hold
    - [x] The lazy, fast, RLE and literal-only token loops emit tokens that
      explain the input (`Lz77.Explains`), `insert` and `insert_run` keeping
      the matcher's bytes
    - [x] `Matcher::of` builds a matcher whose tables lie apart from its bytes
      (`Apart`), and `lz77_tokens`, which `deflate_lowered` calls, runs the
      token loops on it
  - [x] `lower_padded` hands out a block holding the input and 16 more bytes,
    as `lz77_tokens_ok` takes it
  - [x] `build_huffman_tree` gives every symbol of nonzero frequency a length
    of at most `max_bits`, and lengths `Huffman.check` accepts
    - [x] `sort_ranked` permutes its rows
    - [x] `huffman_parents` builds a tree whose leaves' depths, which
      `tree_depth` reaches, fill the Kraft sum exactly
    - [x] `limit_counts`, from counts that oversubscribe the Kraft sum by less
      than the count at `max_bits`, ends with counts that fill it, none past
      `max_bits`
    - [x] `clamped_depths` counts the depths clamped to `max_bits`, and depths
      that fill the Kraft sum give counts `limit_counts` takes
    - [x] `assign_lengths` hands the lengths of the counts `limit_counts`
      leaves to the ranked symbols
    - [x] `build_huffman_tree` runs those pieces over the symbols of nonzero
      frequency
    - [x] `Huffman.check` accepts the lengths `build_huffman_tree` returns,
      the length 1 of a single used distance code included (`tree_left`,
      `one_code`)
  - [x] `gen_huffman_codes` assigns the canonical codes of those lengths
  - [x] `plan_dynamic_block` and `write_dynamic_block` write the header
    `dynamicTables` reads, and `write_tokens` the tokens
    - [x] The tables `write_tokens` reads hold the rows of section 3.2.5, and
      `dist_code` reads a distance's row
    - [x] `write_tokens` writes `blockData`
    - [x] The code length instructions, as `plan_dynamic_block` cuts the
      lengths into runs, describe exactly those lengths
    - [x] `plan_dynamic_block` plans a header `dynamicTables` reads back
    - [x] `write_dynamic_block` writes that header and the tokens
  - [x] `write_fixed_block` and `deflate_stored` write the fixed and stored
    blocks, the stored ones of an input below `2^27 - 2^15` bytes
  - [x] `deflate_lowered` splits the input into blocks whose tokens expand to
    it, the last one marked final, at levels 0 to 9 and every strategy, over an
    input below `2^26` bytes
  - [x] `zlib_wrap` puts the zlib header and a big-endian checksum around the
    blocks
  - [x] `zlib_compress` writes a zlib stream that `decompress .zlib` reads back
  - [x] `gzip_compress` writes a gzip member that `decompress .gzip` reads
    back, under the header `gzip_header_bytes` returns
  - [x] `compress`, from a fresh instance, writes what `decompress` reads back
    in each format, at levels 0 to 9 and every strategy, over an input below
    `2^26` bytes, and for gzip under a header whose optional fields hold under
    `2^26` bytes
- [x] Memory, over an input below `2^26` bytes and for gzip a header as
  `gzip_compress_ok` takes it: `compress` from a fresh instance never traps,
  and leaves a heap (`RoomyHeap`), or for raw at level 0 the fresh instance, on
  which `decode` of what it wrote runs as `decode_zlib_eq` and its siblings
  state from a fresh one (`decode_left`)

#### Done

- [x] Spec decoder for DEFLATE, zlib and gzip; differential oracle and corpus
- [x] Fix the three container gaps the oracle found in `core:zlib`
- [x] CRC-32 table equal to its definition
- [x] Prove `Huffman.decode` returns the symbol whose canonical code (RFC 1951
  section 3.2.2) the input starts with
- [x] Prove the fuel never runs out, so `outOfFuel` is unreachable
- [x] Translate Wado into Lean: `wado lean`, over monomorphized TIR
- [x] Prove the translated SIMD `adler32` equals its definition on every input
- [x] Prove the translated `crc32` equals its definition on every input
- [x] Prove the translated `adler32_combine` gives the checksum of a
  concatenation
- [x] Prove the translated `crc32_combine` gives the checksum of a
  concatenation
- [x] Translate variants, `match`, `LinearArray` and SIMD, and run the
  translated `inflate` and `deflate`
- [x] Translate a `Shared` cell of a scalar, and a `ListView`
- [x] Translate `core:allocator` in place of `Mem`'s own `realloc`, so a
  translation lays blocks out as the Wasm build does
- [x] Prove the translated allocator hands out and takes back blocks without
  touching the others
- [x] Prove the translated `decompress` of a zlib stream equals
  `Zlib.decompress .zlib`, where `zlibAt`'s output, or 2064 bytes per input
  byte where it fails, fits in memory (`decompress_eq`)
  - [x] Its bit buffer reads the spec decoder's bits
  - [x] `inflate_table` builds a table that decodes `Huffman.ofLengths`
    - [x] A model of the main loop holds each code's entry where its bits index
    - [x] A copy of the translated loop body runs the model
    - [x] Tie `passBody` to the translation, and run the code before the loop
    - [x] Prove `inflate_table_runs`' `enough` assumption from the bounds
      `Codes.enough_lens` and `Codes.enough_dists` prove, at the roots the
      decoder asks for
    - [x] Cover the lengths that form no complete code: none, too many, the
      one-code distance table and the rest of the incomplete ones; then lower
      `ENOUGH_DISTS` to the proved bound
  - [x] `decode` and `Output` equal the spec's decode, emit and copy, over
    complete codes
  - [x] `decode` over an empty or one-code distance table reads what the spec
    does. Where the spec reads no symbol, it fails or returns the invalid-code
    entry, which `inflate_codes` refuses: `ddecode_yields` and `dfast_decode`
  - [x] `Output::reserve` grows the output's block, keeping what it holds
  - [x] Blocks equal the spec's over an output whose block `reserve` grows
    - [x] Stored blocks
    - [x] `inflate_codes` and `inflate_fast`
    - [x] Dynamic tables
    - [x] Fixed tables: `fixed_reaches` builds complete codes of section
      3.2.6's lengths, which `litLa_lens` and `distLa_lens` state
  - [x] `inflate_raw_ex` runs the spec's `blocks`: `raw_runs`
  - [x] The whole `decompress`, from a fresh instance: `decompress_eq`
- [x] Prove the translated `decompress` of a gzip input equals
  `Zlib.decompress .gzip` (`decompress_gzip_eq`), every member included
- [x] Prove the translated `decompress` of a raw stream equals
  `Zlib.decompress .raw` (`decompress_raw_eq`)
- [x] Prove the translated `decode` equals `Zlib.decode` for each format
  (`decode_zlib_eq`, `decode_raw_eq`, `decode_gzip_eq`)
- [x] Lift the bound on `max_output` to `i32::MAX`, which `inflate` passes

#### Beside the goal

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
