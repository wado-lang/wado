# DEFLATE Streams — Compressing and Decompressing a Piece at a Time

Status: proposed, and not implemented.

## Context

`wado-lang:websocket` is to support permessage-deflate
([RFC 7692](https://www.rfc-editor.org/rfc/rfc7692)). `core:deflate` cannot carry
it: `compress` and `decode` each take one whole stream, and `DeflateStream`
buffers its input until `finish` compresses all of it at once.

### What permessage-deflate needs

Each direction of a connection is a run of DEFLATE blocks cut into messages.

| RFC 7692   | Rule                                                                                                                       | What `core:deflate` lacks                                                                   |
| ---------- | -------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| §7.2.1     | A message ends with "an empty DEFLATE block with no compression", whose last 4 octets are removed                          | A block that is not final. Only `deflate_stored` writes one, and only before its last block |
| §7.2.1     | "the server MAY take over the LZ77 sliding window used to build the last compressed message"                               | Matches that reach back into earlier input                                                  |
| §7.2.1     | "the server MUST NOT use an LZ77 sliding window longer than the w-th power of 2 bytes", `w` from 8 to 15                   | A window other than 32 KiB when compressing                                                 |
| §7.2.2     | "the server MUST decompress each new message using the LZ77 sliding window used to process the last compressed message"    | A window kept between calls                                                                 |
| §7.2.2     | A message is decompressed after appending `00 00 ff ff`, so its last block is not final                                    | Input that ends between blocks, which `decode` refuses                                      |
| §7.2.1     | "An endpoint MAY use both DEFLATE blocks with the "BFINAL" bit set to 0 and DEFLATE blocks with the "BFINAL" bit set to 1" | Reading on after a final block with the window kept                                         |
| 6455 §10.4 | A limit on the message, which has to hold for what it inflates to                                                          | A limit per call. `max_output` bounds a whole stream                                        |

The decoder already has one piece: `Output::window` refuses a distance past the
window a zlib header declares.

### What it is worth, and what it costs

Keeping the window is what makes compression pay on small messages. The table
gives the compressed size as a share of the input, for the 100 statuses of
`benchmark/json_twitter/twitter.json`. "Whole" sends each status as it is, 4665
bytes on average. "Short" sends five of its fields, 102 bytes on average. Both
were compressed by Node's `zlib.createDeflateRaw`, one sync flush per message,
the 4 octets removed.

| Window                  | Whole | Short |
| ----------------------- | ----: | ----: |
| Emptied at each message | 33.2% | 92.5% |
| 2^15 kept               | 10.6% | 29.8% |
| 2^13 kept               | 12.7% | 29.8% |
| 2^12 kept               | 18.1% | 30.1% |
| 2^11 kept               | 43.4% | 30.5% |
| 2^9 kept                | 51.2% | 31.3% |

A call on a short input is mostly setup. The table gives microseconds per call
of `compress` and `decompress` with `Format::Raw`, over slices of the same file
under `wado run -O2`. `Z_RLE` makes no `Matcher`, so its column is what a call
costs without the hash chains.

| Input bytes | `compress` | `compress`, `Z_RLE` | `decompress` |
| ----------: | ---------: | ------------------: | -----------: |
|          16 |       25.6 |                19.5 |          7.8 |
|          64 |       30.4 |                21.2 |          7.9 |
|         256 |       41.5 |                33.2 |          7.0 |
|        1024 |      105.6 |                90.4 |         11.9 |
|        4096 |      190.9 |               171.2 |         21.4 |

The setup of `compress` has three parts. The table gives microseconds, taken
from the differences between strategies on a 12-byte input:

| Part                                                                                                  | Time |
| ----------------------------------------------------------------------------------------------------- | ---: |
| Planning a dynamic block                                                                              |   11 |
| Building tables that never change: the fixed codes, and those from a length or a distance to its code |    8 |
| Clearing the hash chains                                                                              |    6 |

## Decision

`core:deflate` gets two streams that mirror each other. Each takes input split
anywhere, hands back output as it goes, and keeps its window between calls.
`compress`, `decode` and `decompress` stay and run on the same code, so there is
one encoder and one decoder.

### Names of its own

`core:deflate` is derived from zlib and has a design of its own, so its API
carries no name that only zlib's C interface explains. The streams are written
in these names:

| zlib's name                                                                       | In `core:deflate`                                                         |
| --------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| `Z_DEFAULT_STRATEGY`, `Z_FILTERED`, `Z_HUFFMAN_ONLY`, `Z_RLE`, `Z_FIXED`          | `enum Strategy { Default, Filtered, HuffmanOnly, Rle, Fixed }`            |
| `Z_NO_COMPRESSION`, `Z_BEST_SPEED`, `Z_DEFAULT_COMPRESSION`, `Z_BEST_COMPRESSION` | `NO_COMPRESSION`, `BEST_SPEED`, `DEFAULT_COMPRESSION`, `BEST_COMPRESSION` |
| `MAX_WBITS`                                                                       | `MAX_WINDOW_BITS`                                                         |
| `ZlibError`                                                                       | `DeflateError`                                                            |
| Return codes, flush modes, data types, `Z_DEFLATED`, `zlib_version`               | None: nothing takes or returns them                                       |

### `DeflateStream`

```wado
pub affine struct DeflateStream { /* private */ }

impl DeflateStream {
    pub fn new(
        format: Format,
        level: i32 = DEFAULT_COMPRESSION,
        strategy: Strategy = Strategy::Default,
        window_bits: i32 = MAX_WINDOW_BITS,
    ) -> DeflateStream
        contract 0 <= level <= 9
        contract 8 <= window_bits <= MAX_WINDOW_BITS;

    /// Takes `chunk`, and returns what is ready of the output, often nothing.
    pub fn update<B: AsByteSlice>(&mut self, chunk: B) -> ByteList
        contract !self.is_finished();

    /// Ends the output so far at a byte boundary, so that a decoder given it
    /// can produce every byte `update` took. It ends with an empty stored
    /// block, whose last 4 bytes are `00 00 ff ff`. The window is kept.
    pub fn flush(&mut self) -> ByteList
        contract !self.is_finished();

    /// Writes the final block and the trailer.
    pub fn finish(&mut self) -> ByteList
        contract !self.is_finished();

    /// Starts a new stream with an empty window, and forgets what is pending.
    pub fn reset(&mut self);

    pub fn is_finished(&self) -> bool;
    pub fn set_header(&mut self, header: &GzipHeader);
    pub fn params(&mut self, level: i32, strategy: Strategy)
        contract 0 <= level <= 9;
}
```

`flush` always writes the empty stored block, even with nothing pending. What
is left of an empty message once its 4 octets are removed is then the single
`00` of RFC 7692 §7.2.3.6.

This replaces the `DeflateStream` there is:

- It holds linear memory, so it is `affine`, and `copy` goes.
- `compress` and `bound` go: the free functions `compress` and `compress_bound`
  do the same.
- `pending`, `get_total_in` and `get_total_out` go. The totals overflow an
  `i32` on a long connection, and a caller can count what it passes.

### `InflateStream`

```wado
/// What one `update` decoded, and the input it left.
pub struct Inflated {
    pub output: ByteList,
    /// The input after the end of the stream: empty until the stream ends.
    pub rest: ByteSlice,
}

pub affine struct InflateStream { /* private */ }

impl InflateStream {
    /// A match that reaches further back than 2^`window_bits` bytes is refused.
    pub fn new(format: Format, window_bits: i32 = MAX_WINDOW_BITS) -> InflateStream
        contract 8 <= window_bits <= MAX_WINDOW_BITS;

    /// Decodes as far as `input` allows. Output that would pass `max_output`
    /// in this call fails with `DeflateError::OutputExceedsMax`.
    pub fn update<B: AsByteSlice>(&mut self, input: B, max_output: i32 = i32::MAX) -> Result<Inflated, DeflateError>
        contract max_output >= 0
        contract !self.is_finished() && !self.is_failed();

    /// Whether the input so far ends where `DeflateStream::flush` ends: at a
    /// byte boundary, between two blocks.
    pub fn is_flushed(&self) -> bool;

    /// Whether the final block and the trailer were read.
    pub fn is_finished(&self) -> bool;

    /// Whether an `update` returned an error. Only `reset` leaves that state.
    pub fn is_failed(&self) -> bool;

    /// Starts a raw stream whose matches may reach into this one's output.
    pub fn next_stream(&mut self)
        contract self.is_finished();

    /// Starts a new stream with an empty window.
    pub fn reset(&mut self);
}
```

`max_output` is per call rather than per stream, since a connection's stream has
no end. A caller bounds a message by passing what the message has left.

`next_stream` exists for a final block in the middle of a message. RFC 1951 ends
a stream there, so `update` stops there too, and going on is the caller's
choice.

A call that ends without completing a message is not an error. `is_flushed`
tells a message that ended from one cut short.

### permessage-deflate on them

The RFC 7692 rules stay in `wado-lang:websocket`. `core:deflate` knows nothing of
the 4 octets.

- Sending: `update`, then `flush`, then drop the last 4 bytes.
- Receiving: `update` with each fragment's payload, then with `00 00 ff ff`.
  While the stream is finished, call `next_stream` and `update` with `rest`. The
  message is sound if the stream is flushed at the end.
- `server_max_window_bits` and `client_max_window_bits` are the two
  `window_bits`.
- `server_no_context_takeover` calls `DeflateStream::reset` before each message.
  A message is compressed in one go, so one stream then serves every client.
- `client_no_context_takeover` calls `InflateStream::reset` before each message.

Decoding each fragment as it arrives, rather than the whole message at its end,
lets the connection apply `max_message` and check UTF-8 as it does for
uncompressed messages.

### The encoder keeps its hash chains

The encoder keeps the window, the pending input and the hash chains between
calls. Keeping the window alone, and rebuilding the chains at each message,
would take a tenth of the memory, and more than double the time of a short
message once the window is full. The table gives microseconds, for a 2^15
window under `wado run -O2`:

| Step of a rebuild             | Time |
| ----------------------------- | ---: |
| Clear the head and prev table |  5.8 |
| Hash the window into them     | 40.4 |

Everything the encoder keeps scales with the window, so `window_bits` is what a
server trades for memory. With a head table of 2^`window_bits` entries, the
chains take 8 bytes per byte of window, and the window's buffer at most 2:

| `window_bits` | Encoder | Decoder |
| ------------: | ------: | ------: |
|            15 | 320 KiB |  70 KiB |
|            12 |  40 KiB |  14 KiB |
|             9 |   5 KiB |   7 KiB |

The decoder's column is a buffer of twice the window and the 6 KiB code tables.

Four rules keep a call's cost in proportion to its input:

- The buffer holds between one and two windows of history. It slides only when
  it holds two, by whole windows, so that a position keeps its slot in the
  chains. Each slide rewrites the chains once per window of input.
- `reset` raises the lowest position a match may reach, and clears nothing.
- A match needs 3 bytes to be hashed, so the last 2 positions of a call are
  hashed at the start of the next one.
- A buffer that grew for a large message is given back afterwards.

The tables that never change become globals, as `CRC_TABLE` is.

### The encoder's blocks

Every block writer takes whether its block is final. `compress` still writes
its input as one block. `update` writes a block once enough input is pending,
so a stream's memory does not grow with its length. A stored block is written
through the bit writer, since it may now follow one that ended inside a byte.

### The decoder resumes at a unit

The decoder stops when input runs out, and goes on when more arrives. It does
so by going back to the start of the unit it was reading. The units are:

- a block's header, with a dynamic block's code lengths
- a literal, an end of block, or a match with its extra bits
- the bytes of a stored block that have arrived
- a fixed-size field of a container's header, a byte of a variable-size one, or
  the trailer

Where the input ends inside a unit, the decoder restores the bit position the
unit started at, keeps the unread bytes, and reads the unit again in the next
call. The largest unit is a dynamic block's header, under 300 bytes, so what is
kept and read again is bounded however small the pieces are. The alternative, a
state for every point inside a unit, would put a dispatch into the decoder that
`decode` also runs on.

`inflate_fast` needs no change: it runs only while a whole unit is certain to be
in the input. The slow path records where each unit starts. `decode` refuses a
stream that is not finished when its input ends, as it does now.

### The proofs keep up

`lean/` proves the functions this changes. The theorems about `compress`,
`decode` and `decompress` keep their statements. A change that breaks a proof
repairs it, since a pull request's CI runs no Lean.

## Roadmap

1. The API uses names of its own. Done means: no `pub` item of `core:deflate`
   carries a name of zlib's C interface, and `mise run lean-translate` passes.
2. The constant tables are globals. Done means: a 64-byte `compress` is faster,
   and `mise run benchmark-zlib` is no slower.
3. The encoder core writes blocks that need not be final, with a window of any
   size and history before its input. `DeflateStream` is as above. Done means:
   zlib-rs and Node inflate a flushed stream at every `window_bits`, level and
   strategy; no distance passes the window, checked by reading the blocks;
   `compress` writes the bytes it wrote before; `benchmark-zlib` is no slower;
   `mise run lean-translate` passes.
4. `InflateStream` for `Format::Raw`. Done means: every example of RFC 7692
   §7.2.3 decodes; a stream split at every byte gives what it gives whole; a
   distance past the window is refused; `max_output` holds per call;
   `benchmark-zlib` is no slower; `mise run lean-translate` passes. The
   websocket package can start here.
5. `InflateStream` for `Format::Zlib` and `Format::Gzip`. Done means: the split
   test passes for each header field and trailer.
6. The oracle judges streams. Done means: `lean-deflate-check`'s corpus holds
   flushed streams with kept windows, and the Lean decoder reads them.
7. The streams are proved. Done means: a theorem states that what
   `InflateStream` makes of what `DeflateStream` flushed is the input, for any
   sequence of messages.

## Known gaps

- A preset dictionary (RFC 1950, FDICT) is still refused, though a stream's
  window could hold one.
- `compress` writes one block however long its input is, so its codes do not
  follow input that changes along the way.
