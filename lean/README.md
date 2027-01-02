# Lean

Lean 4 models of what parts of Wado must do, and proofs about them. The first
subject is `core:deflate`. [TODO.md](./TODO.md) lists the work not done yet.

## Translations

What `wado lean` does is called translating. Transpiling would say its output
runs in place of the Wasm build; it is a model to prove things about.
Extraction, in Lean and Rocq, goes the other way: from proved definitions to
code that runs.

Wado offers no way to handle a trap: like C's `abort`, a trap happens only on a
bug. A translation therefore traps wherever the Wasm build does, so a proof that
it never traps covers the Wasm build. It may trap where Wasm does not, and
`Wado/Prelude.lean` says where. The `Trap` kind is a label for debugging, not
part of that agreement. The agreement holds for a build and a run that meet
each of these:

- The build selects the allocator `wado lean` translated, and checks the
  contracts of `vouched` calls only if `wado lean` was given
  `-f contract-checks`.
- The build calls no embedded Wasm asset, whose pages would move the heap.
- The run starts from a fresh instance, in which nothing has allocated, not
  even a host lifting an argument.
- The translation's `init` runs before the function, and every initializer it
  leaves out returns without reaching linear memory or a mutable global, as a
  translated one must. Wasm runs the initializer of every global the build
  keeps before an export; `init` runs those of the globals the translated
  functions reach. An initializer performs no effect, so one that returns and
  reaches neither leaves the state as it found it.
- The host refuses nothing Wasm allows: memory to 4 GiB, GC objects, and the
  call stack the program's call graph needs.
- `wado lean`'s check for a `&` held across a write to its place, a syntactic
  analysis in `wado-compiler/src/lean.rs`, refuses every such program. A
  translation holds the value the place had when the `&` was taken; the
  [TODO](./TODO.md) is to translate the `&` instead.

## core:deflate

`core:deflate` started as a port of zlib 1.3.1, and its output no longer matches
zlib's byte for byte. So "matches zlib" cannot be what makes it correct. Here
the RFCs are the standard instead:

- Decoding must give the output RFC 1951 assigns to a stream, or refuse a stream
  that has none.
- Encoding must give a stream that decodes, by RFC 1951, to the input.
- Adler-32 and CRC-32 must equal their definitions.

### Layout

- `Zlib/` is the RFCs in Lean, with no Wado in it. The decoder
  (`Inflate.lean`, `Container.lean`), the checksums and UTF-8 are written from
  the RFC text in `wado-compiler/ref/`, each definition citing the sentence it
  follows, and are meant to be read as the formats' meaning. The rest writes
  codes, blocks and containers, and proves the decoder reads back what they
  write.
- `Wado/` is what `wado lean` output imports. `Prelude.lean` gives each Wado
  operation Lean lacks its meaning, citing the specification. Linear memory is
  Wasm's, and `realloc` runs the translated `core:allocator`, so blocks lie
  where the Wasm build puts them, for a build and a run
  [Translations](#translations) describes. The other files hold what proofs
  about any translation share, the `wado_step` tactics among them.
- `harness/` holds the Wado sources `wado lean` translates. `deflate_entry.wado`
  names the functions of `core:deflate` that are translated, with all they call;
  the others try the translation itself.
  `deflate_corpus.wado` writes the corpus `Main.lean`, the `deflate-oracle`, judges.
- `Translated/` is what `wado lean` writes from `harness/`, kept out of git.
  Every proof about `core:deflate` reads the one translation
  `Translated/Deflate.lean`, so a proof of a function covers the one its
  callers call.
- `checks/` runs the translations of `harness/` and compares them with what
  the Wado tests assert. `checks/axioms/` holds what `check-axioms` must flag,
  for its own test.
- `proofs/` proves the functions `deflate_entry.wado` names do what `Zlib/` says.
  `TranslatedRoundTrip.lean` puts the directories below together.
  - `runtime/`: what `core:deflate` runs on: `core:allocator`, `String`,
    `ListView`, byte lists and `core:linear`'s arrays, the copies between GC
    arrays and linear memory, and the `wado_step` lemmas over the prelude's
    arrays.
  - `checksum/`: `adler32`, `crc32` and their `combine`.
  - `inflate/`: `decompress` and `decode`, in each format.
  - `deflate/`: `compress`, in each format, and `core:deflate`'s `init`, whose
    initializers build the CRC table and the encoder's tables.

  `inflate/` and `deflate/` build on `runtime/` and `checksum/`. `inflate/`
  imports `TranslatedInit` from `deflate/`, and `deflate/` imports nothing of
  `inflate/`.

A file under `checks/` or `proofs/` is the module of its own name, which
`lakefile.toml` lists in its directory's library, except those of
`checks/axioms/`, which no library holds.
`ReservedWords.lean` prints the words Lean reads as tokens.

### Running

`lean/mise.toml` installs Lean, so only work in this directory fetches it.
`lean-toolchain` names the same version for editors that go through
[elan](https://github.com/leanprover/elan). Run:

```sh
mise run lean-oracle-deflate [seed] [cases]
```

The task builds the oracle and has `core:deflate` write a corpus of `cases` random
inputs. Each input is compressed at a random format, level and strategy, then
damaged four ways. Each is also compressed by a `DeflateStream` with a random
window, handed the input in pieces cut at random, with `flush`, `params` and
`reset` at random between them. The oracle checks four things:

- `core:deflate`'s output decodes to its input, and a `DeflateStream`'s to the
  input it took since its last `reset`.
- What `core:deflate`'s `decompress` and `decode` make of each damaged stream
  matches the decoder's: the same output and, for `decode`, the same bytes
  left and, for gzip, a header whose fields agree with `gzipHeader`'s as the
  proofs state it (`HeaderAgrees`); or a refusal from both.
- What an `InflateStream` makes of each damaged stream, handed to `update` in
  pieces cut at random, matches the decoder's `decode` in the same way, but
  for the header, which it does not keep. A stream still unfinished when the
  input runs out counts as a refusal.
- `core:deflate`'s checksums match the definitions.

Each disagreement is printed, and its stream is kept beside the corpus. A
corpus that ends inside a record, or holds a tag, format or flag its layout
does not define, stops the run.

```sh
mise run lean-translate
```

This writes `ReservedWords.lean`'s words to
`wado-compiler/src/lean_reserved_words.txt`, where `wado lean` reads which
names to quote. It then writes `Translated/` afresh from `harness/`, and
builds every library `lakefile.toml` lists: the checks
compare the translations with the Wado tests, and a proof fails to build once
the translation stops matching it.

### What is proved

Lean checks the proofs. A reader checks each statement below and every
definition it reads, as [REVIEW.md](./REVIEW.md) says. A statement about a
translated function also rests on `Wado/Prelude.lean` and on `wado lean`
translating as [Translations](#translations) states. Each proof
uses only Lean's standard axioms (`propext`, `Classical.choice` and
`Quot.sound`). `mise run lean-translate` ends with `check-axioms`
(`CheckAxioms.lean`), which fails on any declaration that depends on another
axiom, as `sorry` and `native_decide` do. It reads every module outside Lean's
toolchain that the libraries the task builds import, those included.
`mise run -C lean check-axioms-test` checks it against the modules under
`checks/axioms/`.

- The transcription of RFC 1951. `lengthRows_cover` and `distanceRows_cover`:
  the tables of section 3.2.5 cover lengths 3 to 258 and distances 1 to 32768,
  each once. `lengthRows_tight` and `distanceRows_tight`: every code's extra
  bits reach exactly its values, except length code 284's, whose 32nd value is
  no length. `rows_extra`: the Extra Bits columns follow their pattern, which
  with the two above fixes every row. `Canonical.rfc_example`,
  `Canonical.fixed_lit_codes` and `Canonical.fixed_dist_codes`: the code
  assignment reproduces the example of section 3.2.2, and the decoder's fixed
  codes are those section 3.2.6 lists.
- `Lz77.expand_of_explains`: tokens whose back-references are genuine expand to
  the input they explain. A back-reference is genuine when it reaches no further
  back than the start and copies bytes equal to the ones it replaces.
- `Canonical.decode_canonical` and `Canonical.decode_sound`: `Huffman.decode`
  reads the codes of section 3.2.2. On input that starts with a symbol's code,
  it returns that symbol and consumes the code's bits. Every symbol it returns
  is one whose code the input started with and holds whole, and it consumed
  exactly that code. `decode_fails` and `decode_dead`: over a code that leaves
  no bit string unused, it fails only where the input ends; over one of no
  codes longer than one bit, a first bit that is no code fails as
  `invalidCode` on that bit.
- `Encode.code_fits` and `Encode.decode_written`: lengths `Huffman.check`
  accepts give each symbol of length 1 to 15 a code that fits in that length.
  The code's bits (`codeBits`), written among any others and packed into
  bytes as section 3.1.1 says (`packBits`), are read back by `Huffman.decode`
  as the symbol, consuming exactly the code.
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
  `decompress` return.
- `Fuel.decode_nofuel` and `Fuel.decompress_nofuel`: no input makes `decode` or
  `decompress` fail with `outOfFuel`, in any format. `codes`, `readLengths` and
  `blocks` each get at least one more unit of fuel than there are bits left,
  and each pass reads a bit before it recurses. A step that succeeds
  moves the position no earlier and shortens no output (`SafeAt`), so where
  the later blocks succeed, an output past `max` in one block stays past it. `Fuel.skip_enough` and
  `Fuel.members_enough`: the loops over a zero-terminated gzip field and over
  gzip members get more fuel than any input uses, so more fuel changes nothing.
- `Extend.inflateRun_append`: a raw stream that ends within an input ends at
  the same bit, with the same output, within that input followed by any more.
  `inflateRun_extends`: one that fails within an input for a reason other than
  running out of it fails the same there. `Extends m m'` says that wherever `m`
  ends on an input with a result more input cannot change (`Settled`), `m'`
  ends the same on that input followed by any more. `blocks_ext`, `codes_ext` and `readLengths_ext` state
  it of each loop given at least as much fuel, which a longer input gives.
- `Resume.inflateRun_rest`: a raw stream's run is `rest` from its first bit.
  `rest_head`, `codesRest_symbol`, `body_stored`, `body_dynamic` and
  `copy_resume`: where a step of that run succeeds on an input, the run on that
  input followed by any more goes on from where the step ended. A step ends at
  a block boundary (`rest`), a symbol boundary in a compressed block
  (`codesRest`), or a byte in a stored block (`copy`). A loop that does not run
  out of fuel returns the same with more (`blocks_fuel`, `codes_fuel`).
- `Window.blocks_keeps`: the blocks decode from an output with its first bytes
  dropped as they decode from the whole output, but for those bytes, where
  what is left holds a whole window. `Keeps.prepend` states it as an equation.
  `blocks_grows`: a run ends, failing or not, with the output it started from
  and more. `inflateRun_widens`: a stream the spec decodes under a window, it
  decodes the same under any wider one. `Steps.Closed P` says `bind` keeps
  `P`, and `pure`, `throw` and each step that reads or writes the state have
  it, and `Closed.blocks`, `Closed.rest` and `Closed.codesRest` carry it to
  every run.
- `Shift.shifts`: no step of a run reads input behind its position. So a run on
  input with `P` ahead of it, from a position past `P`, is the run on the input
  alone, its position moved past `P` (`Shifts.unshift`, `Result.unshift`).
- `crc32_eq_spec`: the table-driven CRC-32 the oracle runs equals the
  bit-at-a-time definition. `crcBit8_split` proves the step that makes a table
  possible: the eight bit steps of a byte split into those of its low byte and
  a shift, since `crcBit_xor` makes each step linear over XOR. Known answers
  check both definitions against zlib, which no proof here can: a CRC-32 or
  Adler-32 that misread its RFC would still prove equal to its translation.
- `TranslatedAdler32.adler32_eq`: the translated SIMD `adler32` returns
  `Zlib.adler32` of its bytes and leaves memory as it was. Decompression's
  checksum check calls it, and so does compression. The theorem takes a
  `ListView` of fewer than 2^31 bytes, each written in linear memory at the
  view's address, a view not yet dropped, and fuel of a sixteenth of the bytes
  plus 2049. `checked_returns` states it for starting sums below 65521 and any
  offset and length the contract admits.

  The translation keeps three vectors, `sums`, `prefix_sums` and `weighted`,
  each of four 32-bit lanes. It adds up to 2048 blocks of 16 bytes into them,
  then folds them into the two sums once. `go_blocks` proves that the fold
  equals taking the bytes one at a time. `lanes_lt` proves that no lane
  reaches 2^31, so the signed lane extract reads each lane as it is.
- `TranslatedCrc32.crc32_eq`: the translated `crc32` returns `Zlib.crc32` of
  its bytes, and so by `crc32_eq_spec` the bit-at-a-time CRC-32, and leaves
  memory as it was. Its hypotheses are `adler32_eq`'s, with fuel past the
  larger of the length and 256. `checked_returns` states it for any starting
  CRC, offset and length the contract admits. The translation builds the table
  from the global `CRC_TABLE`'s initializer on each call, and `table_returns`
  proves each row is the eight bit steps of its index.
- `TranslatedAdler32Combine.adler32_combine_eq`: given `Zlib.adler32 x`,
  `Zlib.adler32 y` and the length of `y`, below 2^31, the translated
  `adler32_combine` returns `Zlib.adler32 (x ++ y)` and leaves memory as it
  was. `combine_returns` states what the translation computes from the four
  sums, and `go_raw_shift` that starting `y`'s sums from `x`'s adds `x`'s first
  sum to `y`'s second once per byte.
- `TranslatedCrc32Combine.crc32_combine_eq`: given `Zlib.crc32 x`,
  `Zlib.crc32 y` and the length of `y`, below 2^31, the translated
  `crc32_combine` returns `Zlib.crc32 (x ++ y)` and leaves memory as it was,
  with fuel past 32. `crc32_append` proves the CRC of `x ++ y` is `y`'s XOR
  `x`'s taken through a bit step for each bit of `y`. `times_returns` and
  `square_returns` prove the translation's 32-word matrices apply and compose
  those steps.
- `TranslatedInflateBits`: the translated `InflateState` holds `b` bits from
  bit `pos` of its input, least significant first, in `hold`, with `next` at
  the byte after them (`seek`). `need_bits_checked_returns`: `need_bits` pulls
  whole bytes until it holds `n` bits, or fails with `TruncatedDeflateData`
  where the input ends first. `take_bits_in_returns` and
  `drop_to_byte_boundary_in_returns`: taking bits returns the next `n` and moves
  `pos` past them, and the boundary is where a stored block starts. `bits_run`:
  `Zlib.bits` returns the same `n` bits. The translations leave memory as it
  was. A theorem on a piece decodes, as `InflateStream::update` does each
  piece, from a buffer of the input from byte `a` to its end (`Piece`, `seekIn`,
  `FitsIn`), with the bits held reaching byte `a` (`8 * a ≤ pos + b`), so the
  next byte pulled is the piece's. `need_bits_checked_in_returns` and the
  other `_in_` theorems are those on a piece.
- `TranslatedInflateTable.run_decode`: for a complete code whose shortest
  length fits the root, the model's table, after the main loop's last pass,
  holds, for any bits, the entry of the code they start with. A short code's
  entry is in the root table. A long code's root entry points to a sub-table,
  which holds the code's entry. `TranslatedInflateDecode.decode_in_returns`, below,
  states how the decoder reads the entries. `Codes.enough_lens` and
  `Codes.enough_dists` bound the entries used by 852 and 598 under roots of 9
  and 6 bits, the `ENOUGH_LENS` and `ENOUGH_DISTS` of `core:deflate`.
  `TranslatedInflateTableRun.pass_runs`: one pass of `passBody`, the
  translated loop body, moves its locals and the table in linear memory as
  `step` does. `TranslatedInflateTableLoop.main_loop_runs`: the whole loop
  writes `run`'s table.
- `TranslatedInflateTableMain.inflate_table_runs`: the translated
  `inflate_table` writes the table `run` holds after the last code, for the
  code sequence the counting sort gives (`blk`, `workArr`), and returns the
  root's bits and the end of the entries it used. It assumes the
  lengths form a complete code: at least one is nonzero, each is below 16, and
  the Kraft check leaves no code unused. It also assumes no more symbols than
  `codetype`'s table covers (19, 288 or 32), and that the call is one the
  decoder makes (`Caller`): its root, and a bound on the symbols or the longest
  length. `enough_ok` proves the root table and its sub-tables then fit in
  `enough`, the bound `inflate_table` asserts.
- `TranslatedInflateTableHuffman.table_decodes`: for such a code, any bits
  `b` start with the code of a symbol. The root entry at `b`'s first `root`
  bits holds that symbol's entry, or points to a sub-table entry that does. An
  entry's operation and value are the symbol's by `codetype` (`symEnt`). An
  input whose next bits are that code, and that holds them, makes
  `Huffman.decode` of `Huffman.ofLengths` return the symbol.
  `TranslatedInflateTableMain.tables_rows` pins every entry of the base and
  extra-bits tables `symEnt` reads to section 3.2.5's rows, `lengthRows` and
  `distanceRows`.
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
  table.
- `TranslatedInflateDecode.decode_in_returns`: over the table of a complete code
  (`Complete`, the assumptions of `inflate_table_runs`), the translated
  `InflateState::decode` does what `Huffman.decode` does. Where the spec reads
  a symbol, `decode` returns its entry (`decEnt`), with the bit position past
  its code, having pulled the bytes that code needs. Where the spec fails, the
  input ends before any code does (`Complete.fails`), and `decode` fails with
  `TruncatedDeflateData`. `match_unique`: under Kraft's inequality, no bits start
  with two codes, so the entry `decode` finds among the bits it holds is the
  spec's symbol. `decode` only reads memory.
- `TranslatedInflateDecode.ddecode_in_returns`, in `TranslatedInflateDist.lean`: over the distance table of a code
  that is complete, empty or of one length-1 code (`DistOk`), `decode` returns
  the spec's symbol where the spec reads one. Where the spec reads none, the
  two fail for one reason: where the input ends first, the spec with `truncated`
  and `decode` with `TruncatedDeflateData`; on an unused code, the spec with
  `invalidCode` and `decode` by returning the invalid-code entry, which
  `inflate_codes` refuses. `dfast_decode` is the same for the lookup
  `inflate_fast` makes.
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
- `TranslatedInflateStored`: the two translated functions that read a stored
  block, against what the spec's `stored` computes (`stored_spec`), on a piece
  (`TranslatedInflateBits`, above).
  `length_in_returns`: from a bit buffer of under 40 bits (`b < 40`, the most
  `assert state.bits == 0` allows), `stored_length` returns LEN and leaves the
  bit buffer empty past NLEN, or fails where the input ends first or NLEN is
  not LEN's complement. `stored_in_reaches`: `inflate_stored` appends the next `L`
  bytes of the input, where it has them, to the output within `max`, into the
  block `reserve` leaves (`OutG`, below). `stored_full`: where they pass `max`,
  it fails with `OutputExceedsMax` before writing.
- `TranslatedInflateCodesRun.codes_runs`: over a complete literal/length code
  and a distance code that is complete, empty or of one length-1 code
  (`Codes`, `DistOk`), from a bit buffer of under 8 bits and an output
  in a block of the heap (`OutG`), on a piece (`TranslatedInflateBits`, above),
  the translated `inflate_codes` ends where
  the spec's `codes` does (`CodesPost`): with its bit position and output,
  within `max`, and again under 8 bits held. Otherwise it fails, and only where `ErrOk` allows: where the
  spec errs, or with `OutputExceedsMax` where the spec's output passes `max`.
  Where the spec runs out of input, it fails with `TruncatedDeflateData` or
  `OutputExceedsMax`, never as if the data were invalid. Where it fails with
  `TruncatedDeflateData`, its bit position and output are a point from which
  the spec's `codesRest`, on that input followed by any more, ends as it does
  from where the call started (`Rel`). It fails with the state as it was but
  for its input position and bit buffer, and with an output in a block of the
  heap as it was (`Kept`). It needs the spec's fuel past the bits left, which
  `blocks` gives `codes`. Each symbol's `reserve` may move the output to a
  bigger block (`TranslatedInflateGrow.pass_grows`), given
  room under 4 GiB for the block `SYMBOL_ROOM` past an output of `M` bytes
  grows to (`Room`: `base + 8 * (M + 273) + 1024`, with `M = min max Lc`),
  and a frame that reads
  only blocks apart from the output's, in a memory no smaller (`Supported`,
  which the input's bytes meet: `holds_supported`). `base` is the allocator's
  frontier before the output's first growth, past the input and the tables.
  `Lc` bounds the output the spec's run holds where it stops, failing or not
  (`CapOk`). The spec's output only grows (`Zlib.Fuel.SafeAt`), so that
  bound covers every output on the way. `OutG` bounds the frontier by `base`, twice the
  block and 32 bytes for each growth, each at least doubling the block, so
  that room suffices however many times the block grows.
  `symbol_reaches`, over `inflate_symbol`, and `fast_pass` read one symbol
  each, from a block with room for it. `inflate_fast`'s refill ORs a word over bits it already holds, which the input agrees with
  (`lsb_or_overlap`), so its buffer holds the next 64 bits.
- `TranslatedInflateDynamic.dyn_reaches`: from a fitting bit buffer of under
  8 bits, a lengths array of 320 entries and a work array of 288, an empty
  table area of 1450 entries whose frame keeps the input in memory, and fuel
  past `data.size * 8 + 2 ^ 16`, on a piece (`TranslatedInflateBits`, above),
  the translated `read_dynamic_tables` ends as the spec's `dynamicTables` does
  (`DynPost`). Where the spec errs, it fails,
  at a cursor not stated, with the state's table and the frame kept, and with
  `TruncatedDeflateData` where the spec runs out of input.
  Otherwise it reaches the spec's bit position, under 8 bits held, and leaves
  the spec's two codes: the literal/length table complete at the area's
  start, and the distance table after it (`DistTab`). That table is of a code
  complete, empty or of one length-1 code (`DistOk`), with the entries and
  the root bits `inflate_table` builds for it.
- `TranslatedInflateDynamic.fixed_reaches`: from a table area of 1450 entries
  whose writes keep its frame (`Framed`), the translated `load_fixed_tables`
  leaves complete codes of the lengths it stores (`FixedTabs`): the
  literal/length table at the area's start and the distance table after it.
  `litLa_lens` and `distLa_lens` state that those lengths are section
  3.2.6's, `fixedLitLengths` and `fixedDistLengths`.
- `TranslatedInflateNew.new_ok`: on a heap (`Heap`), given fuel past
  `bs.length + 33` and 5800, and room for the table block under 4 GiB
  (`fr + wide 5800 < 2^32`), the translated `InflateState::new` hands out one
  block of 5800 bytes, apart from every other, and keeps `Heap`, the cells,
  every global but the heap's offset, and the bytes outside the block.
- `TranslatedInflateCopy.to_memory_runs`: `gc_array_to_memory` writes the
  bytes a GC array holds from `src` to linear memory at `P`, for
  `src + n < 2^30` and `P + n < 2^32`. `to_list_returns`:
  `memory_to_byte_list` makes a `List<u8>` of the `n` bytes memory holds at
  `P`, for `n < 2^30`, and leaves memory as it was. Both need fuel past `n`.
- `TranslatedInflateBlocks.decode_blocks_resumes`: from an output in a block
  of the heap (`OutG`), beside the table block `InflateStream::whole` hands out
  and the input's bytes in a block of their own (`Loop`), the translated
  `InflateStream::decode_blocks` of a stream stopped at bit `pos` decodes on, on
  a piece (`TranslatedInflateBits`, above), as the spec's run from there does:
  to the byte boundary past the final block, within `max`, or out on an error,
  and only where `ErrOk` allows (`Done`). Its block in hand says how the spec
  goes on from there (`Cont`): from the next block's header, through the bytes
  left of a stored block, or through a compressed block by tables whose
  offsets and root widths the state's fields hold and whose words the table
  block holds. Where it fails with `TruncatedDeflateData`, it stops at such a
  point again (`Stop`). On that input followed by any more, the spec's run from
  where the call started ends as it does from the stop. Every exit holds the
  output the call started with, and more. The bit buffer holds under 8 bits
  between blocks, which is what makes the count whole bytes: `inflate_fast`
  hands back whole bytes, and the slow path pulls one at a time.
  `TranslatedInflateStream.decode_body_resumes` adds what the blocks wrote to
  the member's checksum and size so far (`BodyFrom`, `chkOf`), and keeps the
  `Stop` where the blocks ran out of input. `decode_body_runs` is the member
  decoded whole, from its first block (`BodyDone`).
  `decode_parts_raw_resumes` runs a raw stream on from such a stop: past the
  stream's end where the blocks end, at another `Stop` where the input runs out
  first, and on any other error as `decode_body_resumes` leaves it (`RawFrom`).
- `TranslatedInflateResume.decode_parts_body_resumes`: a raw or zlib stream
  resumed in its body decodes on as a raw one does, and a zlib stream then reads
  its ADLER32 from the same piece: whole, failing its check, or cut short
  (`PartsFrom`). `decode_parts_trailer` reads it the same way for a zlib stream
  resumed in its trailer.
- `TranslatedInflateResume.decode_parts_header`: a zlib stream before its
  header, on a buffer of at least two bytes, reads the header under any window
  up to 2^15 and decodes on into the body from the same buffer, under the
  window the header sets (`hdrWin`). A header the spec does not read fails, with
  an error other than `TruncatedDeflateData`. `decode_parts_header_short`: on
  fewer than two bytes, a zlib stream or a gzip member before its header pauses
  as it was (`read_header_short`).
- `TranslatedInflatePiece.decode_piece_body` and `decode_piece_trailer`: the
  translated `InflateStream::decode_piece`, on a raw or zlib stream paused with
  the bytes from its stop kept unread, in its body (`Paused`) or in its trailer
  (`PausedT`), copies those bytes and the next piece into the stream's staging
  array, grown only where its block is too small, and decodes on from the
  stop. It pauses again on all the input so far, ends where
  the spec's blocks through the piece end and the trailer reads whole (`Tail`),
  or fails with an error that run allows or on a trailer whose check fails
  (`Bad`, `PieceOut`). Each way, the stream keeps the staging array beside the
  output (`OutS`). Where it pauses, it keeps at most `unreadBits / 8` bytes
  unread (`Live.unread`): the stop lies within a dynamic block's header, a
  symbol, or a stored block's header of the input's end (`Near`). So a call
  stages at most `stageMax` bytes, those and a piece of at most 64 KiB. Each
  paused predicate also records that the stream has staged bytes or has been
  fed none, so a piece may be empty: a raw stream fed none, given an empty
  piece, pauses as it was (`decode_piece_fresh`, from `decode_parts_body_empty`,
  which `decode_body_empty` and `decode_blocks_empty` give).
- `TranslatedInflatePiece.decode_piece_header`: `decode_piece` on a zlib stream
  paused before its header with the bytes it holds kept unread (`PausedH`)
  copies those bytes and the next piece into the staging array and reads the header
  from them. It pauses again where the two hold fewer than the header's two
  bytes, fails on a header the spec does not read, and past one it reads
  decodes on into the body as `PieceOut` says (`PieceOutH`). Fed none and
  given an empty piece, a zlib stream or a gzip member pauses as it was
  (`decode_piece_header_empty`).
- `TranslatedInflateWindow.keep_window_ok`: `Output::keep_window` keeps only
  the output's last `keptOf` bytes, the window a match may still reach back
  into. `Live.keep`: the stream paused (`Live`: `Paused` or `PausedT`) on
  those bytes decodes on as the spec's run from the whole output does, the bytes
  dropped put back (`Result.prepend`). `Live.shift`: likewise past the input
  the stream has consumed (`Result.unshift`).
- `TranslatedInflateUpdate.update_ok`: one call of the translated
  `InflateStream::update` on any input, from a raw or zlib stream paused
  with its output at 0, lets the output grow by `max_output`, decodes the input
  in pieces (`loop_ok`, `pass_ok`), returns what they wrote, and keeps the
  window (`CallOut`). It pauses on all the input, ends where the spec's blocks
  end on a prefix of it and the stream's trailer checks (`Done`), or fails as
  `Bad` allows. It needs room under 4 GiB for the staging array, sized by `T`,
  at least `stageMax` bytes and under 2^30, and for eight bytes per
  byte the output may hold once the call returns: the fewer of the window it
  kept plus what `max_output` allows, and what the spec's run holds from all
  the input. The frontier's base, at least those eight
  bytes per byte, stays where the stream opened it, since `keep_window` keeps
  the output's block.
- `TranslatedInflateHeader.update_header_ok`: one call of `update` on any
  input, from a zlib stream paused before its header, reads the header
  in its first pass, then goes as `update_ok` does under the window the header
  sets (`CallOutH`). The first pass holds the header's two bytes whenever the
  stream and the input hold them together, since a piece from byte 0 is 1024
  bytes or the whole input. Short of them, the call returns nothing and pauses
  again.
- `TranslatedInflateGzipLoop.update_gzip_ok`: one call of `update` on any
  input, from a gzip member paused in its header (`PausedG`), reads
  on in the header as the scan of all the input so far goes on (`gloop`), over
  as many of its passes as the header takes. The call pauses again where the
  scan pauses, fails where it fails, and past the header it goes on into the
  body as `update_ok` does (`CallOutG`).
- `Zlib.Prefix.inflateRun_prefix`: what the spec writes from an input, it
  writes as the start of what it writes from that input followed by more,
  however either run ends.
- `TranslatedInflateOpen.new_raw_ok`: `InflateStream::new` opens a raw stream
  paused on no input, the spec's run from its first bit still to come.
  `new_zlib_ok`: it opens a zlib stream paused before its header
  (`PausedH`).
- `TranslatedInflateFeed.update_split`: from a raw stream `InflateStream::new`
  opens, `update` called on each piece in turn (`feedAll`) returns, call by
  call, what the spec writes from all the input so far, past what the calls
  before it returned (`Fed`, `FeedOut`). Where the calls end the stream, none
  failing, all they returned is what `inflateAt` writes from all the pieces,
  however the input was split. A call fails only with an error the spec's run
  allows, and never with `TruncatedDeflateData` (`Fails`). Where the spec ends
  a stream within all the pieces, and each call's `max_output` allows all it
  writes, no call fails and the calls end the stream. It needs every piece
  under 2^30 bytes, empty ones included, `T` at least `stageMax` and below 2^30, and
  each call to fit
  under 4 GiB past one frontier base `fb` (`Room`, for every call: `Fits`).
  `Room` counts the staging array, sized by `T`, and eight bytes for each byte
  the call may hold: twice the window, and the fewer of what its `max_output`
  allows and what the spec writes from all the input so far (`peak`). `fb` is
  at least eight bytes for each of those too. So it
  covers any `max_output`, the default of `i32::MAX` included, and any number
  of calls.
- `TranslatedInflateFeedZlib.update_split_zlib`: the same for a zlib stream
  `InflateStream::new` opens. The spec's run is `zrun`: an error where the
  header is one the spec rejects, and otherwise the blocks from byte 2 under
  the window the header declares, cut to the one the stream allows. Before the
  header a stream is `PausedH`, past it `Fed` (`FedZ`). Where the calls end the
  stream, none failing, all they returned is what `zlibAt` writes from all the
  pieces. Where `zlibAt` decodes all the pieces under a window the header
  declares within the stream's, as it always does under a `window_bits` of 15,
  and each call's `max_output` allows all it writes, no call fails and the
  calls end the stream.
- `TranslatedInflateFeedGzip.update_split_gzip`: the same for a gzip member
  `InflateStream::new` opens. A gzip header has no bound on its length, so the
  calls may read it across any number of pieces. The spec's run is `grun`: the
  scan of the header so far (`gloop`), and past it the blocks under the window
  the stream allows. In its header a member is `PausedG`, past it `Fed`
  (`FedG`). Where the calls end the member, none failing, all they returned is
  what `gzipAt` writes from all the pieces. Where `gzipAt` decodes all the
  pieces under the window the stream allows, and each call's `max_output`
  allows all it writes, no call fails and the calls end the member.
  `TranslatedInflateGzip.gzipAt_widens`: where `gzipAt` decodes a member under
  a window of at most 32 KiB, it decodes it the same under 32 KiB. So under a
  `window_bits` of 15 this covers every member the spec decodes.
  `TranslatedInflateGzipScan.gloop_whole`: a header the spec reads within the
  input, the scan reads whole.
- `TranslatedInflateStream.decode_whole_raw`, `decode_whole_zlib` and
  `TranslatedInflateGzip.decode_whole_gzip`: the translated
  `InflateStream::decode_whole`, on a stream at a member's start (`Fresh`),
  decodes the raw stream, zlib stream or gzip member at byte `t` as `rawAt`,
  `zlibAt` or `gzipAt` does, onto an output that holds `pre` (`WDone`). It ends
  where the spec's member ends, within the input, with the spec's output
  within `max`. Otherwise it returns an error, `OutputExceedsMax` where the
  spec succeeds. For gzip, where the stream keeps a header, its fields agree
  with what `gzipHeader` reads (`HdrW`, `HeaderAgrees`).
- `TranslatedDecompress.decompress_eq`: run after `init` from a fresh
  instance, the translated `decompress` of any format returns what
  `Zlib.decompress` returns, as a `ByteList` of the same bytes
  (`Decompresses`). Where the spec's output passes `max_output`, it returns
  `OutputExceedsMax`; where the spec errs, it returns an error. It needs an
  input under 2^30 bytes (`Rep`), a `max_output` of at most `i32::MAX`, fuel
  past `2^31 + data.size * 16`, for gzip `4 * data.size + 8 < 2^30`, and the
  input and eight bytes per byte of output to fit under 4 GiB with 64 KiB to
  spare (`data.size + 8 * min mx (specPeak fmt data) + 2^16 < 2^32`).
  `specPeak` is what the spec's blocks write, where they end or fail: the one
  stream's for raw and zlib (`runPeak`, 0 past a bad header), and every
  member's for gzip (`gzTail`). So under the default `max_output` of
  `i32::MAX`, it covers an input whose blocks write under about 2^29 bytes,
  whether the spec succeeds or fails. `Output::new` keeps a `max` 273 below
  `i32::MAX` (`clampMax`), which no output that fits reaches. Whatever it
  returns, it leaves the heap holding no block (`mem'.blocks = []`): the run
  frees every block it takes. `decompress_from` runs it from `start` whose
  `realloc` does what a heap's does (`ReallocsAs`), with room on that heap
  below 4 GiB for the input, the output and the tables, so a nonempty input
  decompresses there as `decompress_eq` states, and leaves no block but those
  the heap held before. `first_member` states that `InflateStream::whole` and
  the first `decode_whole` read the spec's first member (`FirstPost`), and
  `loop_reaches` that the loop after it reads the members after the first
  (`member_step`, `MInv`).
- `TranslatedDecompress.decode_eq`: run after `init` from a fresh instance,
  the translated `decode` of any format returns what `Zlib.decode` returns, as
  `Decodes` states: the output as a `ByteList` of the same bytes, and the
  input after the stream as a view of the input's last bytes. Past
  `max_output` it returns `OutputExceedsMax`, and where the spec errs, an
  error. The header is none for zlib and raw. For gzip its fields are those
  of the spec's `gzipHeader` (`HeaderOf`, `HeaderAgrees`): FTEXT, FHCRC,
  MTIME, OS and the extra field's bytes, and the bytes of FNAME and FCOMMENT
  where they are UTF-8 (`TextAgrees`). It needs what `decompress_eq` needs,
  the output bounded by the first stream's alone (`runPeak fmt data 0`).
  `decode_from` runs it from a heap as `decompress_from` does.
- `TranslatedRoundTrip.gzip_header_bytes_reads_back`: the translated
  `gzip_header_bytes` returns bytes from which `gzipHeader`, followed by
  anything, reads back the `GzipHeader` it was given (`specOf`, whose optional
  fields hold Wado's bytes, and `HeaderAgrees`), and ends where those bytes
  end. It needs OS
  below 256, an extra field under 65536 bytes, no zero byte in FNAME or
  FCOMMENT, the three fields under `2^27` bytes together, fuel past `2^28`,
  and room for the header under 4 GiB. It leaves the blocks handed out as they
  were: the copy FHCRC's CRC-32 reads is freed. `Zlib.gzipHeader_headerBytes`
  states the same of the spec's writer, `headerBytes`.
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
  that written as that many bits it is those bits.
- `TranslatedMatcher.match_len_ok`: `match_len` of positions `a` and `b` and a
  cap `m`, over bytes held from below both to 15 past each plus `m`, with
  `m + 16 ≤ 2^31` and fuel past `m`, returns the length of their common run
  capped at `m` (`Run`). `longest_match_ok`: `longest_match` at `pos` over a
  matcher whose bytes are the input and 16 more, whose window is 32768 and
  whose lowest position is 0 (`Whole`), and whose hash tables hold
  any words at all (`Tables`) but hold one in every `prev` slot, returns either the length it was given and
  distance 0, or a longer match of at least 3 bytes and at most
  `min (len - pos) 258` whose bytes repeat those its distance, from 1 to 32768
  and at most `pos`, points back to (`Found`, `BackRef`). It needs the input
  under `2^31 - 16` bytes, `pos` within it, a word in the head table at
  `h`, `h` under 32768, `best`, `max_chain` and `nice_length` under `2^31`, and fuel past
  `max_chain` and 258.
- `TranslatedTokens.literal_tokens_ok` and `rle_tokens_ok`: over the first `n`
  bytes of an array under `2^28` bytes, with fuel past `n` (and past 259 for
  RLE), each returns tokens, packed as `token_pack` packs them, that explain
  those bytes (`Lz77.Explains`) with every copy 3 to 258 bytes long and at most
  32768 back (`Explained`, `BlockWrite.FixedOk`), and leaves memory as it was.
  `fast_tokens_ok` and `lazy_tokens_ok`: from position 0, over a `Whole`
  matcher whose bytes are the input and 16 more, and whose hash tables lie apart from them and from each
  other (`Apart`) and hold a word, any word, in every slot, all three in blocks
  a heap with its frontier below 2 GiB has handed out, holding no other block
  but the blocks `E` (`MT`, `InHeap`), each returns such tokens and the
  matcher as it was, with memory again as `MT` says. They need the input under
  `2^28 - 16` bytes, `max_chain` and `nice_length` under `2^31`, and fuel past
  the input's length, `max_chain` and 258.
- `TranslatedLz77.of_ok`: `Matcher::of` with a window of 32768, over a heap holding the input in a
  block it handed out, builds a matcher whose two tables lie apart from every
  block handed out before and from each other (`Apart`), every slot holding -1
  (`Words`), as `MT` takes them. It needs room for both tables under 2 GiB,
  which `InHeap` keeps for what runs after the matcher, and
  fuel past `2^27 + 33`. `lz77_tokens_ok`: `lz77_tokens`, given such a heap
  holding the input and 16 more bytes in the array it takes, returns tokens
  that explain the input (`Explained`) whatever the strategy, and leaves a
  heap (`Heap`) with its frontier below 2 GiB that holds no block but those it
  held before, the input's freed. It needs what `of_ok` and
  `lazy_tokens_ok` need.
- `TranslatedLz77.lower_padded_ok`: `lower_padded`, run from `mem0` whose
  `realloc` does what a heap's does (`ReallocsAs`: the heap itself, or a fresh
  instance and `started`), over an input held as a `ByteArray` (`Rep`), hands
  out a new block apart from every block the heap handed out before, holding
  the input and 16 zero bytes (`padded`), and leaves a heap. It needs room for
  the block under 4 GiB and fuel past the input's length and the heap's block
  count plus 33. `lowered_tokens_ok`: `lz77_tokens` on what `lower_padded`
  returns gives tokens that explain the
  input, with the input and its padding under `2^28` bytes and what
  `lz77_tokens_ok` needs besides.
- `TranslatedHuffman.sort_ranked_ok`: `sort_ranked`, over a list of under
  `2^30` rows and with fuel past its length, returns a permutation of the rows
  (`List.Perm`).
- `TranslatedHuffmanTree.huffman_parents_ok`: `huffman_parents`, over
  `n ≥ 2` leaves naming distinct symbols below `S` (`Leaves`), with `n ≤ S`,
  `S < 2^28` and fuel past `n`, returns parents that make one full binary tree
  of the leaves and `n - 1` merged nodes (`Forest`). `huffman_depths`: with
  fuel past `2 * S + 1`, `tree_depth` reads each leaf's depth off that tree,
  between 1 and `n - 1`, and the depths fill the Kraft sum exactly:
  `Σ 2^(N - depth) = 2^N` for any `N ≥ n`.
- `TranslatedHuffmanLimit.limit_counts_ok`: `limit_counts`, over the counts of
  `n` codes of lengths 1 to `m` whose Kraft sum is `K`, in units of `2^-m`,
  ends with counts of as many codes whose Kraft sum is exactly `2^m`, and keeps
  the count of length 0. It needs `1 ≤ m ≤ 15`, `n * 2^m < 2^30`, `n ≤ 2^m`,
  `2^m ≤ K`, and either `K ≤ 2^m` or `K` less than `2^m` plus the count of
  length `m`, with fuel past `K + m + 2`.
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
  so do the lengths handed to the ranks, one term per rank.
- `TranslatedHuffmanLengths.build_huffman_tree_ok`: `build_huffman_tree`, over
  the frequencies of `S` symbols in a list of at least `S` entries, each below
  `2^31` and at least one nonzero, with `1 ≤ m ≤ 15`,
  `S ≤ 2^m`, `S * 2^m < 2^30` and fuel past `S * 2^m + 2 * S + m + 3`,
  returns lengths that give every symbol of nonzero frequency a length from 1
  to `m` and every other symbol 0. Over two or more such symbols, the lengths
  fill the Kraft sum exactly: `Σ 2^(m - length) = 2^m`; over one, its length is
  1.
- `TranslatedHuffmanCodes.gen_huffman_codes_ok`: `gen_huffman_codes`, over the
  lengths of `S < 2^28` symbols, none past `m` with `1 ≤ m ≤ 15`, that
  `Huffman.check` does not call oversubscribed, with fuel past `S + m + 40`,
  stores for each symbol
  with a length its code of section 3.2.2 (`Canonical.code`), bits reversed and
  packed with the length, and 0 for the rest (`treeCode`). `kraft_left_eq`:
  `Huffman.left` is the `2^15` bit strings of length 15 less those the lengths'
  Kraft sum covers, so a Kraft sum of exactly 1 leaves it at 0 (`kraft_left`)
  and one of at most 1 leaves it nonnegative (`kraft_le_left`).
- `TranslatedCodeTables.length_codes_ok` and `dist_codes_ok`:
  the globals `LENGTH_CODES` and `DIST_CODES`, with fuel of at least 300, are
  tables whose entry for a length from 3 to 258 is its row of `lengthRows`
  (`lenL_row`). `dist_code_ok`: `dist_code`, over that distance table, gives a
  distance from 1 to 32768 its row of `distanceRows`. `global_bind`, with
  `length_extra`, `length_base`, `dist_extra` and `dist_base`: the global tables
  hold the rows' `extra` and `low` fields.
- `TranslatedWriteTokens.write_tokens_ok`: `write_tokens`, over fewer than
  `2^28` packed tokens that each have codes (`TokenOk`), trees
  `gen_huffman_codes` filled (`treeCode`) with a code for 256, and fuel past the
  token count plus 5, writes `blockData`: each token's bits, then the
  end-of-block code. The bits written before and these stay under `2^31`.
- `TranslatedFixedBlock.write_fixed_block_ok`: `write_fixed_block`, over fewer
  than `2^28` packed tokens the fixed codes can write (`FixedOk`), with fuel
  past the token count plus 1024, writes a fixed block, final or not
  (`fixedBlock`). The bits written before and the block stay under `2^31`.
  `fixed_ltree_ok` and `fixed_dtree_ok` state what the trees `FIXED_LIT_TREE`
  and `FIXED_DIST_TREE` hold. The encoder's distance code has 30 symbols where section 3.2.6 has
  32, and `dist_code_eq` shows the 30 have the same codes.
- `TranslatedInit.init_returns`: `init`, with fuel of at least 650, returns and
  leaves memory as it was.
- `TranslatedStored.deflate_stored_ok`: `deflate_stored`, over an input of
  `n < 2^27` bytes with fuel past `n / 65535 + 4`, returns the bytes of stored
  blocks of its pieces (`chunks`), the last one final. The pieces are under
  65536 bytes each (`chunks_short`) and make up the input (`chunks_flatten`).
  `stored_stream` shows those bytes are the bits `stream` writes for the
  blocks.
- `TranslatedRle.rle_opsOk`: the instructions `rleOps` writes for lengths below
  16 describe exactly those lengths (`OpsOk`), wherever the code length code
  has a code for each symbol they use. `rle_two` shows they use at least two
  symbols when there are at least four lengths and one is not zero.
- `TranslatedDynamicPlan.plan_dynamic_block_ok`: `plan_dynamic_block`, over
  literal/length frequencies below `2^30` that use symbol 256 and at least one
  other, and distance frequencies below `2^30`, with fuel past `10^7`, returns
  a plan (`PlanOk`) whose header `dynamicTables` reads back (`Dyn.Ok`). The
  plan's trees hold the codes of that header's lengths, and its `rle` and
  `rle_extra` hold the header's code length instructions. `Dyn.Ok` admits
  HDIST up to 32, as section 3.2.7 does; the plan's header sends at most 30
  distance lengths (`PlanFor`), as zlib requires of a stream it accepts.
- `TranslatedDynamicBlock.write_dynamic_block_ok`: `write_dynamic_block`, over
  a plan for header `d` (`PlanFor`) and packed tokens whose symbols the plan's
  frequencies count (`FreqOk`), writes a dynamic block, final or not
  (`dynamicBlock final d ts`). It needs fewer than `2^28` tokens, fewer than
  `2^31` bits counting both those already written and the block's, and fuel
  past the token count plus 400. The plan's trees cover all 286 literal/length
  and 30 distance symbols, and `codeBits_trunc` shows a symbol's code is the
  same over the header's fewer lengths.
- `TranslatedBlockFreqs.count_block_freqs_ok`: `count_block_freqs`, over fewer
  than `2^28` packed tokens whose copies are in range (`FixedOk 32768`), with
  fuel past the token count plus 5, returns how often they send each
  literal/length symbol, with one end-of-block code (`freqL`), and each
  distance symbol (`freqD`). `freq_ok` shows every symbol a token
  sends is counted (`FreqOk`).
- `TranslatedDeflateBlock.write_coded_block_ok`: `write_coded_block`, final or
  not, at any strategy, over tokens that explain an input below `2^26` bytes,
  after fewer than `2^29` bits and with fuel past `10^8`, either returns
  `false` and leaves the writer as it was, or appends a block of the tokens, at
  most 19 bits a byte of the input and `2^13` more, that can be read back
  (`Wrote`). `deflate_lowered_block`: the body of `deflate_lowered`
  past its contract check (`deflate_lowered$unchecked`), at a level other than
  0, over an input below `2^26` bytes whose LZ77 pass returned tokens that
  explain it, with fuel past `10^8`, returns the bytes of blocks
  (`packBits (stream 0 bs)`), of at most that many bits, that each can be read back
  (`Block.Ok 32768`) and whose tokens expand to the input (`Inflates`), and
  leaves memory as the LZ77 pass left it. It
  takes what `get_deflate_config` returns for the level and strategy as a hypothesis
  (`hcfg`), which only levels 1 to 9 meet. `deflate_stored_inflates` shows the
  stored blocks of an input below `2^27 - 2^15` bytes inflate to it, and
  `tokensBits_length` that the tokens explaining an input take at most 19 bits
  a byte.
- `TranslatedDeflateLowered.deflate_lowered_ok`: `deflate_lowered`, at a level
  from 0 to 9 and any strategy, over an input below `2^26` bytes that
  `lower_padded` left in a block the heap owns, with room for the LZ77 tables
  under 2 GiB and fuel past `2^28`, returns blocks that inflate to the input
  (`Inflates`) and leaves a heap with the upper 2 GiB free, holding no block
  but those it held before, the input's freed. Level 0 takes its own path, and
  the contract on the lowered length holds. `deflate_config_ok` shows what
  `get_deflate_config` returns at levels 1 to 9 is within what `lz77_tokens_ok`
  takes.
- `TranslatedZlibWrap.zlib_wrap_ok`: `zlib_wrap`, at any level, over fewer than
  `2^28 - 6` bytes, with fuel past 4, returns CMF 120, an FLG that
  `ZlibHeaderOk` accepts and whose FLEVEL is the level's (`flevel`), the bytes
  it was given, then the checksum most significant byte first (`be32`). It
  takes any checksum; `zlib_compress` is what passes the input's `adler32`.
- `TranslatedZlibCompress.zlib_compress_ok`: `zlib_compress`, at a level from 0
  to 9 and any strategy, over an input below `2^26` bytes, run from `mem0`
  whose `realloc` does what a heap's does (`ReallocsAs`), with room on that
  heap below 2 GiB for its lowered copy and two 128 KiB blocks, returns one
  zlib stream that `zlibAt` reads back, whole, into the input, and leaves a
  heap whose free pointer is below `2^31 + 2^28` (`RoomyHeap`) and that holds
  no block but those it held before.
  `gzip_compress_ok`: `gzip_compress`, under the same conditions and with a
  header `gzip_header_bytes_reads_back` takes whose optional fields hold under
  `2^26` bytes, returns one gzip member below `2^28 - 2^24` bytes that `gzipAt`
  reads back, whole, into the input and from which `gzipHeader` reads that
  header back (`specOf`), and leaves such a heap. The member starts with
  `headerBytes` of that header, so FHCRC's CRC16, which `gzipHeader` skips as
  RFC 1952 lets a decompressor, is the one section 2.3.1 defines.
- `TranslatedCompress.compress_raw_ok`, `compress_zlib_ok` and
  `compress_gzip_ok`: run after `init` from a fresh instance, `compress`, at a
  level from 0 to 9 and any strategy, over an input below `2^26` bytes and with
  fuel past `2^28`, returns one stream of that format that `decodeAt` reads
  back, whole, into the input, and leaves a `RoomyHeap`, or for raw the fresh
  instance as it was, holding no block (`mem'.blocks = []`). For gzip, under a
  header as `gzip_compress_ok` takes it, the stream starts with `headerBytes`
  of that header, and `gzipHeader` reads it back. `deflate_raw_ok` states the
  raw format's blocks under the conditions `zlib_compress_ok` takes, and leaves
  `mem0` as it was or a `RoomyHeap` holding no block but those it held before.
- `TranslatedRoundTrip.round_trip_raw`, `round_trip_zlib` and
  `round_trip_gzip`: run after `init` from a fresh instance, `compress`, at a
  level from 0 to 9 and any strategy, over an input below `2^26` bytes, then
  `decode` of what it returned, with a `max_output` from the input's length to
  below `2^31` and fuel past `2^35`, returns the input with nothing after it
  (`ReadsBack`) and leaves the heap holding no block. The header is none for
  raw and zlib, and for gzip, under a header as `gzip_compress_ok` takes it,
  one that agrees with the spec's reading of the header written
  (`HeaderAgrees`). Where its name and comment are UTF-8,
  `holds_of_agrees` turns that into the fields `compress` was given
  (`HeaderHolds`); `decode` replaces bytes that are not.
  `decode_left` runs `decode` on the memory `compress`
  leaves: a `RoomyHeap` through `decode_from`, the fresh instance through
  `decode_copied` from the input `fresh_copies` copies, and leaves no block but those that memory held.
- `TranslatedUtf8.from_utf8_lossy_ok`: the translated
  `String::from_utf8_lossy` of a slice that ends at `b` in its array, with
  `4 * b + 8 < 2^30` and fuel past `b + 4`, returns and leaves memory as it
  was. `from_utf8_lossy_valid`: on bytes from `a` to `b` that are UTF-8
  (`Utf8.Valid`), with `b + 4 < 2^31` and fuel past `b - a`, it returns a
  string of those bytes.
- `Utf8.charLen_encode` and `charLen_sound`: the UTF-8 grammar of RFC 3629
  section 4 (`charLen`) accepts exactly the octets section 3's table encodes a
  character number with (`encode`), for each character number up to U+10FFFF
  but the surrogates (`Scalar`). `validFrom_iff`: `validFrom`, which the oracle
  runs, holds exactly where `Valid` does.
- `TranslatedAllocatorRealloc`: `realloc` over the translated allocator keeps
  `Heap`. `realloc_alloc_ok`: from nothing, `n` bytes with `0 < n < 2^31`,
  given fuel past `bs.length + 33` and room for the rounded block under 4 GiB
  (`fr + wide n < 2^32`, where `wide n` adds the tags and rounds to 16 bytes),
  are handed out unwritten, within memory and apart from every block handed
  out. `realloc_free_ok`: a block handed out is given back, its bytes
  unwritten. Each keeps the bytes and written flags of every other block
  handed out (`KeepsOthers`), the cells and the other globals. A
  `realloc` that resizes a block is not covered; `core:deflate` calls none.
  `started_heap` and `realloc_first`: the first `realloc` from the memory a
  module starts with runs from a state `Heap` holds of. `allocate_ok` and
  `free_ok` state the same of `fl_allocate` and `fl_free` over the words.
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
  the cells and the other globals.

### Choices the RFCs leave to a decoder

The RFCs fix the output of every conforming stream. RFC 1952 section 2.3.1.2
lets a decoder decide whether to check some fields of a gzip member. The last
row is no such choice: RFC 1952 names FNAME and FCOMMENT ISO 8859-1, and
`core:deflate` reads them as UTF-8 only.

| Field                           | Decoder here | `core:deflate`        |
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

`mise run lean-oracle-deflate 2 1000` on 11.0 MB of input:

| Measure                       | Rate     |
| ----------------------------- | -------- |
| `core:deflate` deflate, `-O2` | 22 MB/s  |
| `core:deflate` inflate, `-O2` | 177 MB/s |
| Lean decoder (spec) inflate   | 22 MB/s  |
| Lean Adler-32 and CRC-32      | 113 MB/s |

The two habits [docs/proving.md](./docs/proving.md#speed-of-compiled-code) lists slowed
the Lean decoder by a factor of three.

### Input bounds

The translated `decode` inverts the translated `compress` (`round_trip_raw`,
`round_trip_zlib` and `round_trip_gzip`). It does for every input below `2^26`
bytes, every format, level and strategy, and every gzip header the setters of
`GzipHeader` accept whose optional fields hold under `2^26` bytes.

The bound is the proofs', not `core:deflate`'s. At up to 19 bits a byte, such an input keeps a block below the
`2^31` bits the `BitWriter` proofs count in, and below the `2^28` bytes of
`List<u8>` that `push_ok` is proved for. Lifting it means counting in wider numbers
through every proof that carries those counts. `core:deflate`'s own bit counts do
not wrap: it prices a block in `i64`, and `BitWriter` holds fewer than 32
unwritten bits.
