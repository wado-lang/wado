# Wado Benchmarks

Performance comparison of Wado (Wasm/wasmtime) against native compilers.

Environment: Wado 2026-12-09, wasmtime 51.0.0, gcc 15.2.0, wasi-sdk 34.0,
rustc 1.100.0, Node.js v26.13.0, Bun 1.4.5, Ubuntu 26.04 x86_64 (Linux 7.0).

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
| **Wado**          | 2.66 k tokens/s |  85.374 ms | 1.00x   |
| **Wado** (no-pgo) | 2.65 k tokens/s |  85.732 ms | 1.00x   |
| Rust              | 2.45 k tokens/s |  92.474 ms | 1.08x   |
| JavaScript        | 1.72 k tokens/s | 131.782 ms | 1.54x   |

<!-- END GENERATED -->

Infer — 24 samples of the forward path alone, no gradients:

<!-- BEGIN GENERATED: microgpt/infer -->

| Implementation    |      Throughput |    ms/iter | vs best |
| ----------------- | --------------: | ---------: | ------- |
| **Wado**          | 5.49 k tokens/s |  69.944 ms | 1.00x   |
| **Wado** (no-pgo) | 5.44 k tokens/s |  70.629 ms | 1.01x   |
| JavaScript        | 3.86 k tokens/s |  99.569 ms | 1.42x   |
| Rust              | 2.99 k tokens/s | 128.308 ms | 1.83x   |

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
| JavaScript        | 7.68 M px/s | 102.448 ms | 1.00x   |
| **Wado** (no-pgo) | 7.61 M px/s | 103.347 ms | 1.01x   |
| **Wado**          | 7.61 M px/s | 103.349 ms | 1.01x   |
| C                 | 7.56 M px/s | 103.998 ms | 1.02x   |

<!-- END GENERATED -->

### Sieve

Sieve of Eratosthenes up to 2M (array operations).

<!-- BEGIN GENERATED: sieve -->

| Implementation    |      Throughput |  ms/iter | vs best |
| ----------------- | --------------: | -------: | ------- |
| C                 |   1.05 G nums/s | 1.909 ms | 1.00x   |
| **Wado**          | 661.11 M nums/s | 3.025 ms | 1.58x   |
| **Wado** (no-pgo) | 659.70 M nums/s | 3.031 ms | 1.59x   |
| JavaScript        | 554.68 M nums/s | 3.606 ms | 1.89x   |

<!-- END GENERATED -->

The 2 MB buffer stays within the L2 TLB's 4K-page reach. A larger one makes the
row turn on whether a runtime's allocator got transparent huge pages.

### Float-to-String

1M f64 conversions to fixed-point string (`%.6f`).

<!-- BEGIN GENERATED: fts -->

| Implementation    |     Throughput |   ms/iter | vs best |
| ----------------- | -------------: | --------: | ------- |
| **Wado**          | 29.02 M conv/s | 34.453 ms | 1.00x   |
| **Wado** (no-pgo) | 28.20 M conv/s | 35.456 ms | 1.03x   |
| Rust (core::fmt)  | 19.62 M conv/s | 50.970 ms | 1.48x   |
| C (printf)        | 11.64 M conv/s | 85.897 ms | 2.49x   |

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
| Rust (serde_json)            |  2.26 GB/s | 0.280 ms | 1.00x   |
| JavaScript (JSON)            |  1.60 GB/s | 0.394 ms | 1.41x   |
| **Wado** (core:json)         |  1.27 GB/s | 0.495 ms | 1.77x   |
| **Wado** (core:json, no-pgo) |  1.07 GB/s | 0.587 ms | 2.10x   |

<!-- END GENERATED -->

JSON deserialize:

<!-- BEGIN GENERATED: json-twitter/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            | 606.79 MB/s | 1.041 ms | 1.00x   |
| JavaScript (JSON)            | 580.25 MB/s | 1.088 ms | 1.05x   |
| **Wado** (core:json)         | 330.64 MB/s | 1.909 ms | 1.84x   |
| **Wado** (core:json, no-pgo) | 323.76 MB/s | 1.950 ms | 1.87x   |

<!-- END GENERATED -->

CBOR serialize:

<!-- BEGIN GENERATED: cbor-twitter/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_cbor)            |  2.51 GB/s | 0.252 ms | 1.00x   |
| **Wado** (core:cbor)         |  2.38 GB/s | 0.265 ms | 1.05x   |
| **Wado** (core:cbor, no-pgo) |  1.96 GB/s | 0.323 ms | 1.28x   |

<!-- END GENERATED -->

CBOR deserialize:

<!-- BEGIN GENERATED: cbor-twitter/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_cbor)            | 891.00 MB/s | 0.709 ms | 1.00x   |
| **Wado** (core:cbor)         | 682.64 MB/s | 0.925 ms | 1.31x   |
| **Wado** (core:cbor, no-pgo) | 637.12 MB/s | 0.991 ms | 1.40x   |

<!-- END GENERATED -->

### canada

`canada.json` (2251051 bytes): a GeoJSON FeatureCollection with 55,563
coordinate points.

JSON serialize:

<!-- BEGIN GENERATED: json-canada/ser -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            | 936.10 MB/s | 2.405 ms | 1.00x   |
| JavaScript (JSON)            | 568.59 MB/s | 3.959 ms | 1.65x   |
| **Wado** (core:json)         | 402.28 MB/s | 5.595 ms | 2.33x   |
| **Wado** (core:json, no-pgo) | 368.01 MB/s | 6.116 ms | 2.54x   |

<!-- END GENERATED -->

JSON deserialize:

<!-- BEGIN GENERATED: json-canada/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            | 488.52 MB/s | 4.608 ms | 1.00x   |
| JavaScript (JSON)            | 368.37 MB/s | 6.111 ms | 1.33x   |
| **Wado** (core:json)         | 298.45 MB/s | 7.542 ms | 1.64x   |
| **Wado** (core:json, no-pgo) | 262.46 MB/s | 8.576 ms | 1.86x   |

<!-- END GENERATED -->

CBOR serialize:

<!-- BEGIN GENERATED: cbor-canada/ser -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_cbor)            |   2.47 GB/s | 0.910 ms | 1.00x   |
| **Wado** (core:cbor)         |   1.22 GB/s | 1.849 ms | 2.03x   |
| **Wado** (core:cbor, no-pgo) | 919.76 MB/s | 2.447 ms | 2.69x   |

<!-- END GENERATED -->

CBOR deserialize:

<!-- BEGIN GENERATED: cbor-canada/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_cbor)            |   1.24 GB/s | 1.817 ms | 1.00x   |
| **Wado** (core:cbor)         | 799.39 MB/s | 2.815 ms | 1.55x   |
| **Wado** (core:cbor, no-pgo) | 592.57 MB/s | 3.798 ms | 2.09x   |

<!-- END GENERATED -->

### catalog

`citm_catalog.json` (1727204 bytes): a CITM event catalog with 184 events and
243 performances.

JSON serialize:

<!-- BEGIN GENERATED: json-catalog/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_json)            |  4.14 GB/s | 0.417 ms | 1.00x   |
| **Wado** (core:json)         |  3.12 GB/s | 0.552 ms | 1.32x   |
| **Wado** (core:json, no-pgo) |  2.67 GB/s | 0.646 ms | 1.55x   |
| JavaScript (JSON)            |  1.45 GB/s | 1.194 ms | 2.86x   |

<!-- END GENERATED -->

JSON deserialize:

<!-- BEGIN GENERATED: json-catalog/de -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (serde_json)            | 976.10 MB/s | 1.769 ms | 1.00x   |
| JavaScript (JSON)            | 759.21 MB/s | 2.275 ms | 1.29x   |
| **Wado** (core:json)         | 574.72 MB/s | 3.005 ms | 1.70x   |
| **Wado** (core:json, no-pgo) | 565.10 MB/s | 3.056 ms | 1.73x   |

<!-- END GENERATED -->

CBOR serialize:

<!-- BEGIN GENERATED: cbor-catalog/ser -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| **Wado** (core:cbor)         |  4.53 GB/s | 0.381 ms | 1.00x   |
| Rust (serde_cbor)            |  3.74 GB/s | 0.462 ms | 1.21x   |
| **Wado** (core:cbor, no-pgo) |  3.40 GB/s | 0.508 ms | 1.33x   |

<!-- END GENERATED -->

CBOR deserialize:

<!-- BEGIN GENERATED: cbor-catalog/de -->

| Implementation               | Throughput |  ms/iter | vs best |
| ---------------------------- | ---------: | -------: | ------- |
| Rust (serde_cbor)            |  2.68 GB/s | 0.645 ms | 1.00x   |
| **Wado** (core:cbor)         |  1.36 GB/s | 1.273 ms | 1.97x   |
| **Wado** (core:cbor, no-pgo) |  1.20 GB/s | 1.437 ms | 2.23x   |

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
| Rust (zlib-rs)               | 323.50 MB/s | 1.952 ms | 1.00x   |
| JavaScript (node:zlib)       | 204.36 MB/s | 3.090 ms | 1.58x   |
| **Wado** (core:zlib)         | 139.35 MB/s | 4.531 ms | 2.32x   |
| **Wado** (core:zlib, no-pgo) | 138.87 MB/s | 4.547 ms | 2.33x   |
| C (zlib 1.3.1, Wasm)         | 129.72 MB/s | 4.868 ms | 2.49x   |

<!-- END GENERATED -->

Decompress:

<!-- BEGIN GENERATED: zlib/decompress -->

| Implementation               |  Throughput |  ms/iter | vs best |
| ---------------------------- | ----------: | -------: | ------- |
| Rust (zlib-rs)               |   3.04 GB/s | 0.208 ms | 1.00x   |
| JavaScript (node:zlib)       |   2.06 GB/s | 0.306 ms | 1.47x   |
| **Wado** (core:zlib, no-pgo) | 958.87 MB/s | 0.658 ms | 3.16x   |
| **Wado** (core:zlib)         | 956.82 MB/s | 0.660 ms | 3.17x   |
| C (zlib 1.3.1, Wasm)         | 844.23 MB/s | 0.748 ms | 3.60x   |

<!-- END GENERATED -->

## Parsing

### SQL Parse

Parse 81 SQL statements (13321 bytes). Two parsers are generated from the same
`SQLite.g4` — the Gale one and ANTLR4's own (Java) — alongside the hand-written
`sqlparser-rs`.

<!-- BEGIN GENERATED: sqlite-parse -->

| Implementation          | Throughput |    ms/iter | vs best |
| ----------------------- | ---------: | ---------: | ------- |
| **Wado** (Gale)         | 19.75 MB/s |   0.674 ms | 1.00x   |
| **Wado** (Gale, no-pgo) | 19.72 MB/s |   0.675 ms | 1.00x   |
| Rust (sqlparser-rs)     | 12.61 MB/s |   1.056 ms | 1.57x   |
| Java (ANTLR4)           |  0.10 MB/s | 127.170 ms | 188.68x |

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
| **Gale** (Wado, no-pgo)       | 14.54 MB/s | 0.916 ms | 1.00x   |
| **Gale** (Wado)               | 14.35 MB/s | 0.928 ms | 1.01x   |
| Prism.js                      | 11.91 MB/s | 1.119 ms | 1.22x   |
| Lezer (CodeMirror)            |  4.88 MB/s | 2.729 ms | 2.98x   |
| tree-sitter (Rust native)     |  4.77 MB/s | 2.792 ms | 3.05x   |
| tree-sitter (web-tree-sitter) |  2.82 MB/s | 4.724 ms | 5.16x   |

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

| Implementation          |   Throughput |   ms/iter | vs best |
| ----------------------- | -----------: | --------: | ------- |
| Java (ANTLR4)           | 1000.55 KB/s | 43.368 ms | 1.00x   |
| **Wado** (Gale)         |  483.53 KB/s | 89.739 ms | 2.07x   |
| **Wado** (Gale, no-pgo) |  475.76 KB/s | 91.206 ms | 2.10x   |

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

| Benchmark                      | PGO vs `no-pgo` |
| ------------------------------ | --------------: |
| microgpt / Wado / train        |           +0.4% |
| microgpt / Wado / infer        |           noise |
| mandelbrot / Wado              |           noise |
| sieve / Wado                   |           noise |
| fts / Wado                     |           +2.9% |
| json_twitter / Wado / ser      |          +18.6% |
| json_twitter / Wado / de       |           +2.1% |
| cbor_twitter / Wado / ser      |          +21.9% |
| cbor_twitter / Wado / de       |           +7.1% |
| cbor_canada / Wado / ser       |          +32.3% |
| cbor_canada / Wado / de        |          +34.9% |
| cbor_catalog / Wado / ser      |          +33.3% |
| cbor_catalog / Wado / de       |          +12.9% |
| json_canada / Wado / ser       |           +9.3% |
| json_canada / Wado / de        |          +13.7% |
| json_catalog / Wado / ser      |          +17.0% |
| json_catalog / Wado / de       |           noise |
| zlib_bench / Wado / compress   |           noise |
| zlib_bench / Wado / decompress |           noise |
| sqlite_parse / Wado            |           noise |
| syntax_highlight / Wado        |           -1.3% |
| gale_gen / Wado                |           noise |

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
