# Wado Benchmarks

Performance comparison of Wado (Wasm/wasmtime) against native compilers.

Environment: Wado 2026-12-24, wasmtime 51.0.0, gcc 15.2.0, wasi-sdk 35.0,
rustc 1.100.0, Node.js v26.15.1, Bun 1.4.5, Ubuntu 26.04 x86_64 (Linux 7.0).

Throughput is work per second (higher is better), with per-iteration time in
parentheses. Native rows are optimized builds (C `gcc -O3`, Rust release, Wado
`-O2` with the benchmark's recorded [profile](#profile-guided-optimization));
JavaScript runs on Node.js. A Wado row marked `no-pgo` is the same program built
with `-f no-pgo`. No C or Rust row uses a profile, so that row is the one to
compare with them on equal terms. `vs best` is the fastest row's throughput over
this row's (1.00x = fastest). Absolute throughput is machine-dependent, so compare
by `vs best`. Each figure is the best of three runs.

Benchmarks are grouped into four sections: pure computation, serialization &
compression, parsing, and application server.

## Pure Computation

### MicroGPT

A character-level GPT on a scalar autograd object graph: one layer, 16 embedding
dimensions, 4 heads, 4,096 parameters. A port of
[Andrej Karpathy's microgpt](https://gist.github.com/karpathy/8627fe009c40f57531cb18360106ce95);
`example/microgpt.wado` is the full version.

The other rows in this section loop over flat arrays. This one walks a graph of
small heap objects: a training step builds 31k to 89k nodes, traverses them
depth-first, and accumulates gradients back through them.

Train — 32 steps, one per document, of forward, backward and Adam:

<!-- BEGIN GENERATED: microgpt/train -->

| Implementation    |      Throughput |    ms/iter | vs best |
| ----------------- | --------------: | ---------: | ------- |
| **Wado** (no-pgo) | 2.62 k tokens/s |  86.600 ms | 1.00x   |
| **Wado**          | 2.56 k tokens/s |  88.714 ms | 1.02x   |
| Rust              | 2.44 k tokens/s |  92.971 ms | 1.07x   |
| JavaScript        | 1.70 k tokens/s | 133.680 ms | 1.54x   |

<!-- END GENERATED -->

Infer — 24 samples of the forward path alone, no gradients:

<!-- BEGIN GENERATED: microgpt/infer -->

| Implementation    |      Throughput |    ms/iter | vs best |
| ----------------- | --------------: | ---------: | ------- |
| **Wado**          | 6.04 k tokens/s |  63.599 ms | 1.00x   |
| **Wado** (no-pgo) | 5.35 k tokens/s |  71.781 ms | 1.13x   |
| JavaScript        | 3.89 k tokens/s |  98.682 ms | 1.55x   |
| Rust              | 3.00 k tokens/s | 128.058 ms | 2.01x   |

<!-- END GENERATED -->

Training spends most of its time in the backward pass, which
sorts the whole graph topologically and then walks every edge again: pointer
chasing over GC objects. Inference never builds that traversal.

Each sample also runs the full 16-position attention window, deeper than any
training step reaches on this corpus: the longest name gives 11 positions and
the mean is 7, and attention cost grows with the square of the position count.

Rust makes a node a `usize` index into a `Vec<Value>`, because a `&mut` into a
growing `Vec` is what the borrow checker forbids. Wado's `Graph::value` returns
that `&mut Value` and a node holds those handles as its children, which is the
shape the Python original has.

All three arms print the same final loss and generate the same sample, so they
are the same computation.

The JavaScript rows run at the best semi-space size found, as
[GC heap size](#gc-heap-size) shows.

### Mandelbrot

1024x768 fractal, max 256 iterations (float arithmetic).

<!-- BEGIN GENERATED: mandelbrot -->

| Implementation    |  Throughput |    ms/iter | vs best |
| ----------------- | ----------: | ---------: | ------- |
| JavaScript        | 7.68 M px/s | 102.441 ms | 1.00x   |
| **Wado** (no-pgo) | 7.61 M px/s | 103.352 ms | 1.01x   |
| **Wado**          | 7.61 M px/s | 103.367 ms | 1.01x   |
| C                 | 7.56 M px/s | 104.000 ms | 1.02x   |

<!-- END GENERATED -->

### Sieve

Sieve of Eratosthenes up to 2M (array operations).

<!-- BEGIN GENERATED: sieve -->

| Implementation    |         Throughput |  ms/iter | vs best |
| ----------------- | -----------------: | -------: | ------- |
| C                 |   1.04 G numbers/s | 1.919 ms | 1.00x   |
| **Wado**          | 609.18 M numbers/s | 3.283 ms | 1.71x   |
| **Wado** (no-pgo) | 607.62 M numbers/s | 3.292 ms | 1.72x   |
| JavaScript        | 555.48 M numbers/s | 3.600 ms | 1.88x   |

<!-- END GENERATED -->

The 2 MB buffer stays within the L2 TLB's 4K-page reach. A larger one makes the
row turn on whether a runtime's allocator got transparent huge pages.

### Float-to-String

1M f64 conversions to fixed-point string (`%.6f`).

<!-- BEGIN GENERATED: fts -->

| Implementation    |            Throughput |   ms/iter | vs best |
| ----------------- | --------------------: | --------: | ------- |
| **Wado**          | 29.62 M conversions/s | 33.755 ms | 1.00x   |
| **Wado** (no-pgo) | 28.83 M conversions/s | 34.686 ms | 1.03x   |
| Rust (core::fmt)  | 19.56 M conversions/s | 51.113 ms | 1.51x   |
| C (printf)        | 11.70 M conversions/s | 85.465 ms | 2.53x   |

<!-- END GENERATED -->

## Serialization & Compression

Each dataset is measured under two codecs, JSON and CBOR, over the same Wado
data types. Each codec is a comparison of its own: JSON puts `core:json` (Wado)
against `serde_json` (Rust) and `JSON.stringify` / `JSON.parse` (JS), CBOR puts
`core:cbor` (Wado) against `serde_cbor` (Rust). Throughput is reported over the
JSON source size in both, so the CBOR figures stay readable next to the JSON
ones; `vs best` ranks within one codec.

Every row starts and ends at UTF-8 bytes; the JS ones go through `TextEncoder`
and `TextDecoder` to get there. What they build still differs — Rust and Wado a
typed struct tree, `JSON.parse` an untyped object graph with no type checking.

### twitter

`twitter.json` (631514 bytes): a Twitter API search response with 100 statuses.

JSON serialize:

<!-- BEGIN GENERATED: json-twitter/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_json)            |  2.25 GB/s | 0.280 ms | 1.00x   |
| JavaScript (JSON)            |  1.58 GB/s | 0.400 ms | 1.43x   |
| **Wado** (core:json)         |  1.28 GB/s | 0.492 ms | 1.76x   |
| **Wado** (core:json, no-pgo) |  1.04 GB/s | 0.605 ms | 2.16x   |

<!-- END GENERATED -->

JSON deserialize:

<!-- BEGIN GENERATED: json-twitter/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            | 607.36 MB/s | 1.040 ms | 1.00x   |
| JavaScript (JSON)            | 589.54 MB/s | 1.071 ms | 1.03x   |
| **Wado** (core:json, no-pgo) | 348.34 MB/s | 1.813 ms | 1.74x   |
| **Wado** (core:json)         | 329.29 MB/s | 1.918 ms | 1.84x   |

<!-- END GENERATED -->

CBOR serialize:

<!-- BEGIN GENERATED: cbor-twitter/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_cbor)            |  2.48 GB/s | 0.255 ms | 1.00x   |
| **Wado** (core:cbor)         |  2.36 GB/s | 0.268 ms | 1.05x   |
| **Wado** (core:cbor, no-pgo) |  1.93 GB/s | 0.327 ms | 1.29x   |

<!-- END GENERATED -->

CBOR deserialize:

<!-- BEGIN GENERATED: cbor-twitter/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_cbor)            | 889.76 MB/s | 0.710 ms | 1.00x   |
| **Wado** (core:cbor)         | 680.01 MB/s | 0.929 ms | 1.31x   |
| **Wado** (core:cbor, no-pgo) | 652.94 MB/s | 0.967 ms | 1.36x   |

<!-- END GENERATED -->

### canada

`canada.json` (2251051 bytes): a GeoJSON FeatureCollection with 55,563
coordinate points.

JSON serialize:

<!-- BEGIN GENERATED: json-canada/ser -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            | 931.29 MB/s | 2.417 ms | 1.00x   |
| JavaScript (JSON)            | 562.23 MB/s | 4.004 ms | 1.66x   |
| **Wado** (core:json)         | 400.92 MB/s | 5.615 ms | 2.32x   |
| **Wado** (core:json, no-pgo) | 374.12 MB/s | 6.017 ms | 2.49x   |

<!-- END GENERATED -->

JSON deserialize:

<!-- BEGIN GENERATED: json-canada/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            | 494.74 MB/s | 4.550 ms | 1.00x   |
| JavaScript (JSON)            | 343.49 MB/s | 6.553 ms | 1.44x   |
| **Wado** (core:json)         | 308.16 MB/s | 7.305 ms | 1.61x   |
| **Wado** (core:json, no-pgo) | 273.17 MB/s | 8.241 ms | 1.81x   |

<!-- END GENERATED -->

CBOR serialize:

<!-- BEGIN GENERATED: cbor-canada/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_cbor)            |  2.48 GB/s | 0.906 ms | 1.00x   |
| **Wado** (core:cbor)         |  1.16 GB/s | 1.948 ms | 2.15x   |
| **Wado** (core:cbor, no-pgo) |  1.10 GB/s | 2.047 ms | 2.26x   |

<!-- END GENERATED -->

CBOR deserialize:

<!-- BEGIN GENERATED: cbor-canada/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_cbor)            |   1.15 GB/s | 1.963 ms | 1.00x   |
| **Wado** (core:cbor)         | 813.32 MB/s | 2.768 ms | 1.41x   |
| **Wado** (core:cbor, no-pgo) | 667.10 MB/s | 3.374 ms | 1.72x   |

<!-- END GENERATED -->

### catalog

`citm_catalog.json` (1727204 bytes): a CITM event catalog with 184 events and
243 performances.

JSON serialize:

<!-- BEGIN GENERATED: json-catalog/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_json)            |  4.13 GB/s | 0.418 ms | 1.00x   |
| **Wado** (core:json)         |  3.14 GB/s | 0.550 ms | 1.32x   |
| **Wado** (core:json, no-pgo) |  2.68 GB/s | 0.645 ms | 1.54x   |
| JavaScript (JSON)            |  1.43 GB/s | 1.204 ms | 2.88x   |

<!-- END GENERATED -->

JSON deserialize:

<!-- BEGIN GENERATED: json-catalog/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            |   1.03 GB/s | 1.676 ms | 1.00x   |
| JavaScript (JSON)            | 754.30 MB/s | 2.290 ms | 1.37x   |
| **Wado** (core:json)         | 578.17 MB/s | 2.987 ms | 1.78x   |
| **Wado** (core:json, no-pgo) | 575.91 MB/s | 2.999 ms | 1.79x   |

<!-- END GENERATED -->

CBOR serialize:

<!-- BEGIN GENERATED: cbor-catalog/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| **Wado** (core:cbor)         |  4.66 GB/s | 0.371 ms | 1.00x   |
| **Wado** (core:cbor, no-pgo) |  3.49 GB/s | 0.494 ms | 1.33x   |
| Rust (serde_cbor)            |  3.46 GB/s | 0.500 ms | 1.35x   |

<!-- END GENERATED -->

CBOR deserialize:

<!-- BEGIN GENERATED: cbor-catalog/de -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_cbor)            |  2.70 GB/s | 0.639 ms | 1.00x   |
| **Wado** (core:cbor)         |  1.37 GB/s | 1.257 ms | 1.97x   |
| **Wado** (core:cbor, no-pgo) |  1.24 GB/s | 1.390 ms | 2.18x   |

<!-- END GENERATED -->

### Compression: zlib

zlib compression and decompression of `twitter.json` (631514 bytes). The C row
is compiled to Wasm with wasi-sdk's clang `-O3` and run on wasmtime; the Rust
and JavaScript rows are native. Every row compresses at deflate level 6, but
each library's level table trades ratio for speed a little differently, so the
rows differ in output size and each decompresses the stream it produced.

Compress:

<!-- BEGIN GENERATED: zlib/compress -->

| Implementation                  |  Throughput |  ms/iter | vs best |
| ------------------------------- | ----------: | -------: | ------- |
| Rust (zlib-rs)                  | 323.44 MB/s | 1.952 ms | 1.00x   |
| JavaScript (node:zlib)          | 200.67 MB/s | 3.147 ms | 1.61x   |
| **Wado** (core:deflate)         | 136.45 MB/s | 4.628 ms | 2.37x   |
| C (zlib 1.3.1, Wasm)            | 128.97 MB/s | 4.897 ms | 2.51x   |
| **Wado** (core:deflate, no-pgo) | 125.48 MB/s | 5.033 ms | 2.58x   |

<!-- END GENERATED -->

Decompress:

<!-- BEGIN GENERATED: zlib/decompress -->

| Implementation                  |  Throughput |  ms/iter | vs best |
| ------------------------------- | ----------: | -------: | ------- |
| Rust (zlib-rs)                  |   3.07 GB/s | 0.206 ms | 1.00x   |
| JavaScript (node:zlib)          |   1.92 GB/s | 0.330 ms | 1.60x   |
| **Wado** (core:deflate)         | 952.20 MB/s | 0.663 ms | 3.22x   |
| **Wado** (core:deflate, no-pgo) | 944.97 MB/s | 0.668 ms | 3.25x   |
| C (zlib 1.3.1, Wasm)            | 904.41 MB/s | 0.698 ms | 3.39x   |

<!-- END GENERATED -->

## Parsing

### SQL Parse

Parse 81 SQL statements (13321 bytes). Two parsers are generated from the same
`SQLite.g4` — the Gale one and ANTLR4's own (Java) — alongside the hand-written
`sqlparser-rs`.

<!-- BEGIN GENERATED: sqlite-parse -->

| Implementation          |  Throughput |    ms/iter | vs best |
| ----------------------- | ----------: | ---------: | ------- |
| **Wado** (Gale, no-pgo) |  19.90 MB/s |   0.669 ms | 1.00x   |
| **Wado** (Gale)         |  19.79 MB/s |   0.673 ms | 1.01x   |
| Rust (sqlparser-rs)     |  12.62 MB/s |   1.055 ms | 1.58x   |
| Java (ANTLR4)           | 105.34 KB/s | 126.462 ms | 188.96x |

<!-- END GENERATED -->

The Gale parser is generated with `prediction: "longest"`: every decision is settled by
generated code, with no ATN simulator at run time.

Java (ANTLR4) is the head-to-head for Gale's generated parser, on the JVM and
JIT-warmed to steady state, so the gap is algorithmic rather than a warmup
artifact. The cost is full-context LL — this
grammar's ambiguities defeat the two-stage SLL fast path. Needs `java`; skipped
if absent.

### Syntax Highlight

Highlight 81 SQL statements (13321 bytes). Gale-generated highlighter vs four
reference SQL highlighters:

- **Prism.js** — regex-based, the speed reference
- **tree-sitter (Rust native)** — same `tree-sitter-sequel` grammar used by the
  JS row below, run as a Rust binary
- **Lezer (CodeMirror)** — `@codemirror/lang-sql` + `@lezer/highlight`, a
  pure-JS LR parser
- **tree-sitter (web-tree-sitter)** — official JS WASM binding, same
  `tree-sitter-sequel` grammar as the Rust row (upstream
  `@derekstride/tree-sitter-sql`)

Labels here name the highlighter rather than the language: this benchmark is
about what a browser would run.

<!-- BEGIN GENERATED: syntax-highlight -->

| Implementation                | Throughput |  ms/iter | vs best |
| ----------------------------- | ---------: | -------: | ------- |
| **Gale** (Wado, no-pgo)       | 14.41 MB/s | 0.925 ms | 1.00x   |
| **Gale** (Wado)               | 14.37 MB/s | 0.927 ms | 1.00x   |
| Prism.js                      | 11.93 MB/s | 1.117 ms | 1.21x   |
| Lezer (CodeMirror)            |  4.77 MB/s | 2.793 ms | 3.02x   |
| tree-sitter (Rust native)     |  4.76 MB/s | 2.796 ms | 3.02x   |
| tree-sitter (web-tree-sitter) |  2.78 MB/s | 4.790 ms | 5.18x   |

<!-- END GENERATED -->

The Gale highlighter's parser is generated with `prediction: "longest"`, as in SQL Parse.

Every highlighter parses the corpus without errors: a highlighter that gives up
on a region skips the work of colouring it, so the constructs two of them
mishandled are written another way at the same token count.

### Grammar Generation

Generate a Rust parser from an ANTLR4 `.g4` grammar. Gale is an
ANTLR4-compatible generator, so the head-to-head comparison is against
[ANTLR4](https://www.antlr.org/) itself over the **identical grammar** —
`RustLexer.g4` + `RustParser.g4` (43392 bytes), same input, same ALL(\*)
algorithm family, both emitting a parser. Throughput is grammar bytes processed
per second (higher is better).

<!-- BEGIN GENERATED: gale-gen -->

| Implementation          |  Throughput |   ms/iter | vs best |
| ----------------------- | ----------: | --------: | ------- |
| Java (ANTLR4)           |   1.02 MB/s | 42.447 ms | 1.00x   |
| **Wado** (Gale)         | 494.44 KB/s | 87.760 ms | 2.07x   |
| **Wado** (Gale, no-pgo) | 481.58 KB/s | 90.103 ms | 2.12x   |

<!-- END GENERATED -->

Every row runs in-process and warm, emitting a parser and no listeners: Gale a
Wado recursive-descent one from memory, ANTLR4 Java onto disk. Gale generates
with `prediction: "longest"`, so the parser it emits carries no ATN simulator.

ANTLR4 also re-reads the grammars each iteration; both terms are small next to
generation. That row needs `java`/`javac` and is skipped without them.

## Application Server

### HTTP Routing

End-to-end HTTP throughput of `wado serve` vs [Hono](https://hono.dev/) on
Node.js and Bun, vs native-Rust [Axum](https://github.com/tokio-rs/axum), over
Hono's official router benchmark route set driven with `oha`. See
`http_routing/README.md` for the full route set and methodology.

Throughput (requests/sec, higher is better), all over HTTP/1.1. Every server
gets the same worker count and the same pinned cores. The Wado column applies
the recorded profile, and these tables have no `no-pgo` column.

One worker — a 1-core container scaled out horizontally:

| Request                         | Rust (Axum) | JavaScript (Hono on Bun) | JavaScript (Hono on Node) | **Wado** (wado serve) |
| ------------------------------- | ----------: | -----------------------: | ------------------------: | --------------------: |
| `GET /user`                     |     140,291 |                  127,995 |                    66,761 |                54,700 |
| `GET /user/lookup/username/hey` |     135,937 |                  121,555 |                    62,121 |                52,165 |
| `POST /event/abcd1234/comment`  |     135,280 |                  121,237 |                    52,254 |                52,324 |
| `GET /static/index.html`        |     135,762 |                  119,982 |                    62,190 |                52,619 |

Four workers — a small VM running one instance:

| Request                         | Rust (Axum) | JavaScript (Hono on Bun) | JavaScript (Hono on Node) | **Wado** (wado serve) |
| ------------------------------- | ----------: | -----------------------: | ------------------------: | --------------------: |
| `GET /user`                     |     475,247 |                  459,416 |                   239,929 |               190,783 |
| `GET /user/lookup/username/hey` |     467,993 |                  432,039 |                   225,742 |               182,132 |
| `POST /event/abcd1234/comment`  |     458,920 |                  435,228 |                   188,460 |               182,265 |
| `GET /static/index.html`        |     462,527 |                  433,533 |                   218,554 |               183,589 |

What separates `wado serve` from Axum is the component-model boundary, not the
compiled code.
Lifting the arguments of a `wasi:http` call and lowering its result costs
several times the guest code that call wraps.

`SHAPES` names worker counts, not cores. Scaling past them is a question this
harness cannot answer: the generator-to-server thread ratio moves the result
more than the cores do, and it shifts with every point.

The Axum row at four workers is a floor — `oha` runs out of CPU there before the
server does, so the figure is the generator's limit rather than Axum's.

HTTP routing needs `oha` and Bun, and is measured separately
(`SLICE=10 ROUNDS=3 SHAPES="1 4" mise run benchmark-http-routing`).

## Profile-Guided Optimization

A Wado build applies the profile each benchmark's `#[workload]` recorded into
its `pgo/`. The table below compares that build with `-f no-pgo`, which ignores
the profile and keeps the source's `cold_path()` markers. `+` means the PGO
build is faster.

The PGO build's fuel at `-O2` is in [`fuel.json`](./fuel.json), which
`mise run update-baselines` records. Fuel does not depend on the host, so one
run per build settles it, and a flag measures the other:

```sh
wado test -O2 --allocator freelist --report-fuel --test-name fuel benchmark            # PGO
wado test -O2 --allocator freelist --report-fuel --test-name fuel -f no-pgo benchmark
```

Wall clock, best of three: the PGO and `no-pgo` figures are the tables above,
from `mise run benchmark-all`. A comparison reads `noise` where the two builds'
ranges overlap, as `tools/ab.wado` judges:

<!-- BEGIN GENERATED: pgo -->

| Benchmark          | PGO vs `no-pgo` |
| ------------------ | --------------: |
| microgpt / train   |           -2.4% |
| microgpt / infer   |          +12.9% |
| mandelbrot         |           noise |
| sieve              |           noise |
| fts                |           noise |
| json-twitter / ser |          +22.8% |
| json-twitter / de  |           -5.5% |
| cbor-twitter / ser |          +22.1% |
| cbor-twitter / de  |           +4.1% |
| cbor-canada / ser  |           +5.0% |
| cbor-canada / de   |          +21.9% |
| cbor-catalog / ser |          +33.3% |
| cbor-catalog / de  |          +10.6% |
| json-canada / ser  |           +7.2% |
| json-canada / de   |          +12.8% |
| json-catalog / ser |          +17.3% |
| json-catalog / de  |           +0.4% |
| zlib / compress    |           noise |
| zlib / decompress  |           +0.8% |
| sqlite-parse       |           noise |
| syntax-highlight   |           noise |
| gale-gen           |           +2.7% |

<!-- END GENERATED -->

## Running

```sh
mise run benchmark-all              # run all

# pure computation
mise run benchmark-microgpt         # autograd object graph
mise run benchmark-mandelbrot       # float arithmetic
mise run benchmark-sieve            # array operations
mise run benchmark-fts              # float-to-string

# serialization & compression
mise run benchmark-json-twitter     # JSON ser/de (631 KB)
mise run benchmark-json-canada      # JSON ser/de (2.3 MB)
mise run benchmark-json-catalog     # JSON ser/de (1.7 MB)
mise run benchmark-cbor             # CBOR ser/de (twitter, canada, catalog)
mise run benchmark-zlib             # compression

# parsing
mise run benchmark-sqlite-parse     # SQL parsing
mise run benchmark-syntax-highlight # syntax highlighting
mise run benchmark-gale-highlight-html # HTML with embedded CSS/JS
mise run benchmark-gale-gen         # Gale generator over the Rust grammar
mise run benchmark-re               # regular expression search (Re vs Node's RegExp)

# application server
mise run benchmark-http-routing     # HTTP routing (wado serve vs Hono vs Axum)
mise run -C benchmark http-routing-wado # wado serve alone, one worker, GET /user
```

A run records each phase of each row that exits successfully in
`results/<time>.jsonl`, or in the new file `BENCH_OUT` names. The tables above,
marked `BEGIN GENERATED`, are rewritten from the best of several runs; a table
whose arm the runs lack is kept as it was. `tools/pick.wado` prints that choice, and
`tools/ab.wado` compares two compilers' runs:

```sh
mise run benchmark-update-readme results/<run1>.jsonl results/<run2>.jsonl results/<run3>.jsonl
```

Prerequisites: `cc` and `cargo` (system); `node`, `bun` and `java` (managed by
`mise install`). The ANTLR4 reference rows (gale-gen, sqlite-parse) fetch the
jar to `~/.cache/gale`, and are skipped if `java` or `javac` is absent.

Each benchmark has its own directory with every implementation side by side.
Each `json_*` directory defines a schema module (`twitter_schema.wado`,
`canada_schema.wado`, `catalog_schema.wado`) that the JSON and CBOR benchmarks
both import, so the two codecs are compared over identical data types.

### GC heap size

`wado run` starts a guest with a 256 MiB GC heap, and `--gc-heap-initial`
changes it. The copying collector splits that into two semi-spaces, so a
program allocates through half of it between collections. A larger heap trades
resident memory for fewer of them, and `wado run --gc-log` shows each one.

Every row runs at the default, which is what a program gets.

gale_gen allocates enough that its time depends on where its collections land,
and its ranking against another build can flip between two nearby heap sizes.

microgpt depends on the size more than any other row. A sample's graph stays
live until the sample ends, so a collection copies as much of that graph as
exists where it lands. A semi-space that holds a whole number of samples lands
every collection at the same point of a sample. The best size moves with what a
sample allocates, so a change that moves that needs a new sweep. A much larger
heap is no cure: the program never leaves its first pass through the heap, and
each new page costs a fault.

At 512 MiB json-catalog, zlib and sqlite-parse are all slower and the rest are
flat, and `wado serve` measures the same at either size.

Left to resize its new space, V8 swings microgpt's JavaScript rows between runs.
That benchmark fixes it with `--min-semi-space-size` and `--max-semi-space-size`
at `MICROGPT_NODE_SEMI_SPACE`, the size that does best across both rows. The
other JavaScript rows run at V8's default. Five runs per size, in ms/iter:

| Semi-space size | Train fastest | Train slowest | Infer fastest | Infer slowest |
| --------------- | ------------: | ------------: | ------------: | ------------: |
| V8's default    |         172.7 |         202.6 |         109.2 |         329.7 |
| 64 MiB          |         159.2 |         168.4 |          98.8 |         107.2 |
| 96 MiB          |         140.5 |         149.1 |          94.6 |         101.9 |
| 128 MiB         |         131.5 |         134.4 |          99.5 |         101.1 |
| 192 MiB         |         128.7 |         131.8 |         108.0 |         109.6 |
| 256 MiB         |         150.7 |         153.0 |         104.3 |         105.8 |

## Profiling

```sh
# Guest profiling (all platforms) — view at https://profiler.firefox.com/
wado run --profile guest prog.wado
wado run --profile guest,output.json,5 prog.wado  # custom path, 5ms interval

# Linux perf
perf record -k mono wado run --profile jitdump prog.wado  # detailed (jitdump)
perf record -k mono wado run --profile perfmap prog.wado  # simple (perfmap)
samply record wado run --profile perfmap prog.wado         # samply
```
