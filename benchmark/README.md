# Wado Benchmarks

Performance comparison of Wado (Wasm/wasmtime) against native compilers.

Environment: Wado 2026-12-23, wasmtime 51.0.0, gcc 15.2.0, wasi-sdk 35.0,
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
| **Wado** (no-pgo) | 2.62 k tokens/s |  86.551 ms | 1.00x   |
| **Wado**          | 2.54 k tokens/s |  89.294 ms | 1.03x   |
| Rust              | 2.45 k tokens/s |  92.829 ms | 1.07x   |
| JavaScript        | 1.72 k tokens/s | 132.288 ms | 1.53x   |

<!-- END GENERATED -->

Infer — 24 samples of the forward path alone, no gradients:

<!-- BEGIN GENERATED: microgpt/infer -->

| Implementation    |      Throughput |    ms/iter | vs best |
| ----------------- | --------------: | ---------: | ------- |
| **Wado**          | 6.07 k tokens/s |  63.293 ms | 1.00x   |
| **Wado** (no-pgo) | 5.45 k tokens/s |  70.399 ms | 1.11x   |
| JavaScript        | 3.84 k tokens/s | 100.044 ms | 1.58x   |
| Rust              | 3.00 k tokens/s | 127.939 ms | 2.02x   |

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
| JavaScript        | 7.68 M px/s | 102.464 ms | 1.00x   |
| **Wado** (no-pgo) | 7.61 M px/s | 103.330 ms | 1.01x   |
| **Wado**          | 7.61 M px/s | 103.343 ms | 1.01x   |
| C                 | 7.56 M px/s | 104.000 ms | 1.01x   |

<!-- END GENERATED -->

### Sieve

Sieve of Eratosthenes up to 2M (array operations).

<!-- BEGIN GENERATED: sieve -->

| Implementation    |         Throughput |  ms/iter | vs best |
| ----------------- | -----------------: | -------: | ------- |
| C                 |   1.04 G numbers/s | 1.928 ms | 1.00x   |
| **Wado**          | 626.15 M numbers/s | 3.194 ms | 1.66x   |
| JavaScript        | 554.92 M numbers/s | 3.604 ms | 1.87x   |
| **Wado** (no-pgo) | 507.26 M numbers/s | 3.943 ms | 2.04x   |

<!-- END GENERATED -->

The 2 MB buffer stays within the L2 TLB's 4K-page reach. A larger one makes the
row turn on whether a runtime's allocator got transparent huge pages.

### Float-to-String

1M f64 conversions to fixed-point string (`%.6f`).

<!-- BEGIN GENERATED: fts -->

| Implementation    |            Throughput |   ms/iter | vs best |
| ----------------- | --------------------: | --------: | ------- |
| **Wado**          | 29.56 M conversions/s | 33.825 ms | 1.00x   |
| **Wado** (no-pgo) | 28.85 M conversions/s | 34.667 ms | 1.02x   |
| Rust (core::fmt)  | 19.56 M conversions/s | 51.128 ms | 1.51x   |
| C (printf)        | 11.71 M conversions/s | 85.399 ms | 2.52x   |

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

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            |   2.25 GB/s | 0.280 ms | 1.00x   |
| JavaScript (JSON)            |   1.56 GB/s | 0.404 ms | 1.44x   |
| **Wado** (core:json)         |   1.28 GB/s | 0.493 ms | 1.76x   |
| **Wado** (core:json, no-pgo) | 761.70 MB/s | 0.829 ms | 2.96x   |

<!-- END GENERATED -->

JSON deserialize:

<!-- BEGIN GENERATED: json-twitter/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            | 610.94 MB/s | 1.034 ms | 1.00x   |
| JavaScript (JSON)            | 587.85 MB/s | 1.074 ms | 1.04x   |
| **Wado** (core:json, no-pgo) | 351.42 MB/s | 1.797 ms | 1.74x   |
| **Wado** (core:json)         | 327.98 MB/s | 1.925 ms | 1.86x   |

<!-- END GENERATED -->

CBOR serialize:

<!-- BEGIN GENERATED: cbor-twitter/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_cbor)            |  2.49 GB/s | 0.254 ms | 1.00x   |
| **Wado** (core:cbor)         |  2.34 GB/s | 0.270 ms | 1.07x   |
| **Wado** (core:cbor, no-pgo) |  1.93 GB/s | 0.327 ms | 1.29x   |

<!-- END GENERATED -->

CBOR deserialize:

<!-- BEGIN GENERATED: cbor-twitter/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_cbor)            | 895.72 MB/s | 0.705 ms | 1.00x   |
| **Wado** (core:cbor)         | 684.43 MB/s | 0.923 ms | 1.31x   |
| **Wado** (core:cbor, no-pgo) | 656.37 MB/s | 0.962 ms | 1.36x   |

<!-- END GENERATED -->

### canada

`canada.json` (2251051 bytes): a GeoJSON FeatureCollection with 55,563
coordinate points.

JSON serialize:

<!-- BEGIN GENERATED: json-canada/ser -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            | 925.98 MB/s | 2.431 ms | 1.00x   |
| JavaScript (JSON)            | 559.45 MB/s | 4.024 ms | 1.66x   |
| **Wado** (core:json)         | 400.57 MB/s | 5.620 ms | 2.31x   |
| **Wado** (core:json, no-pgo) | 370.59 MB/s | 6.074 ms | 2.50x   |

<!-- END GENERATED -->

JSON deserialize:

<!-- BEGIN GENERATED: json-canada/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            | 494.62 MB/s | 4.551 ms | 1.00x   |
| JavaScript (JSON)            | 345.28 MB/s | 6.520 ms | 1.43x   |
| **Wado** (core:json)         | 308.67 MB/s | 7.293 ms | 1.60x   |
| **Wado** (core:json, no-pgo) | 274.34 MB/s | 8.205 ms | 1.80x   |

<!-- END GENERATED -->

CBOR serialize:

<!-- BEGIN GENERATED: cbor-canada/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_cbor)            |  2.48 GB/s | 0.906 ms | 1.00x   |
| **Wado** (core:cbor)         |  1.16 GB/s | 1.948 ms | 2.15x   |
| **Wado** (core:cbor, no-pgo) |  1.10 GB/s | 2.046 ms | 2.26x   |

<!-- END GENERATED -->

CBOR deserialize:

<!-- BEGIN GENERATED: cbor-canada/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_cbor)            |   1.23 GB/s | 1.833 ms | 1.00x   |
| **Wado** (core:cbor)         | 813.50 MB/s | 2.767 ms | 1.51x   |
| **Wado** (core:cbor, no-pgo) | 668.24 MB/s | 3.369 ms | 1.84x   |

<!-- END GENERATED -->

### catalog

`citm_catalog.json` (1727204 bytes): a CITM event catalog with 184 events and
243 performances.

JSON serialize:

<!-- BEGIN GENERATED: json-catalog/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_json)            |  4.13 GB/s | 0.418 ms | 1.00x   |
| **Wado** (core:json)         |  3.13 GB/s | 0.552 ms | 1.32x   |
| **Wado** (core:json, no-pgo) |  1.93 GB/s | 0.894 ms | 2.14x   |
| JavaScript (JSON)            |  1.43 GB/s | 1.204 ms | 2.88x   |

<!-- END GENERATED -->

JSON deserialize:

<!-- BEGIN GENERATED: json-catalog/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            |   1.03 GB/s | 1.676 ms | 1.00x   |
| JavaScript (JSON)            | 764.02 MB/s | 2.261 ms | 1.35x   |
| **Wado** (core:json, no-pgo) | 574.13 MB/s | 3.008 ms | 1.80x   |
| **Wado** (core:json)         | 567.45 MB/s | 3.044 ms | 1.82x   |

<!-- END GENERATED -->

CBOR serialize:

<!-- BEGIN GENERATED: cbor-catalog/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| **Wado** (core:cbor)         |  4.64 GB/s | 0.372 ms | 1.00x   |
| **Wado** (core:cbor, no-pgo) |  3.50 GB/s | 0.493 ms | 1.32x   |
| Rust (serde_cbor)            |  3.46 GB/s | 0.500 ms | 1.34x   |

<!-- END GENERATED -->

CBOR deserialize:

<!-- BEGIN GENERATED: cbor-catalog/de -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_cbor)            |  2.71 GB/s | 0.638 ms | 1.00x   |
| **Wado** (core:cbor)         |  1.37 GB/s | 1.265 ms | 1.98x   |
| **Wado** (core:cbor, no-pgo) |  1.25 GB/s | 1.386 ms | 2.17x   |

<!-- END GENERATED -->

### Compression: zlib

zlib compression and decompression of `twitter.json` (631514 bytes). The C row
is compiled to Wasm with wasi-sdk's clang `-O3` and run on wasmtime; the Rust
and JavaScript rows are native. Every row compresses at deflate level 6, but
each library's level table trades ratio for speed a little differently, so the
rows differ in output size and each decompresses the stream it produced.

Compress:

<!-- BEGIN GENERATED: zlib/compress -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (zlib-rs)               | 323.61 MB/s | 1.951 ms | 1.00x   |
| JavaScript (node:zlib)       | 200.80 MB/s | 3.145 ms | 1.61x   |
| **Wado** (core:zlib)         | 136.69 MB/s | 4.620 ms | 2.37x   |
| C (zlib 1.3.1, Wasm)         | 129.01 MB/s | 4.895 ms | 2.51x   |
| **Wado** (core:zlib, no-pgo) | 125.60 MB/s | 5.028 ms | 2.58x   |

<!-- END GENERATED -->

Decompress:

<!-- BEGIN GENERATED: zlib/decompress -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (zlib-rs)               |   3.07 GB/s | 0.206 ms | 1.00x   |
| JavaScript (node:zlib)       |   1.94 GB/s | 0.326 ms | 1.58x   |
| **Wado** (core:zlib)         | 952.79 MB/s | 0.663 ms | 3.22x   |
| **Wado** (core:zlib, no-pgo) | 947.10 MB/s | 0.667 ms | 3.24x   |
| C (zlib 1.3.1, Wasm)         | 905.52 MB/s | 0.697 ms | 3.39x   |

<!-- END GENERATED -->

## Parsing

### SQL Parse

Parse 81 SQL statements (13321 bytes). Two parsers are generated from the same
`SQLite.g4` — the Gale one and ANTLR4's own (Java) — alongside the hand-written
`sqlparser-rs`.

<!-- BEGIN GENERATED: sqlite-parse -->

| Implementation          |  Throughput |    ms/iter | vs best |
| ----------------------- | ----------: | ---------: | ------- |
| **Wado** (Gale)         |  19.97 MB/s |   0.667 ms | 1.00x   |
| **Wado** (Gale, no-pgo) |  19.87 MB/s |   0.670 ms | 1.00x   |
| Rust (sqlparser-rs)     |  12.71 MB/s |   1.048 ms | 1.57x   |
| Java (ANTLR4)           | 105.19 KB/s | 126.641 ms | 189.81x |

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
| **Gale** (Wado)               | 14.46 MB/s | 0.921 ms | 1.00x   |
| **Gale** (Wado, no-pgo)       | 14.41 MB/s | 0.924 ms | 1.00x   |
| Prism.js                      | 11.35 MB/s | 1.173 ms | 1.27x   |
| Lezer (CodeMirror)            |  4.89 MB/s | 2.727 ms | 2.96x   |
| tree-sitter (Rust native)     |  4.76 MB/s | 2.800 ms | 3.04x   |
| tree-sitter (web-tree-sitter) |  2.79 MB/s | 4.778 ms | 5.19x   |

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
| Java (ANTLR4)           |   1.01 MB/s | 43.174 ms | 1.00x   |
| **Wado** (Gale)         | 495.12 KB/s | 87.640 ms | 2.03x   |
| **Wado** (Gale, no-pgo) | 479.33 KB/s | 90.526 ms | 2.10x   |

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
| microgpt / train   |           -3.1% |
| microgpt / infer   |          +11.2% |
| mandelbrot         |           -0.0% |
| sieve              |           noise |
| fts                |           +2.5% |
| json-twitter / ser |          +68.3% |
| json-twitter / de  |           -6.7% |
| cbor-twitter / ser |          +21.1% |
| cbor-twitter / de  |           +4.3% |
| cbor-canada / ser  |           +5.1% |
| cbor-canada / de   |          +21.7% |
| cbor-catalog / ser |          +32.4% |
| cbor-catalog / de  |           +9.5% |
| json-canada / ser  |           +8.1% |
| json-canada / de   |          +12.5% |
| json-catalog / ser |          +61.9% |
| json-catalog / de  |           -1.2% |
| zlib / compress    |           +8.8% |
| zlib / decompress  |           noise |
| sqlite-parse       |           noise |
| syntax-highlight   |           noise |
| gale-gen           |           +3.3% |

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
