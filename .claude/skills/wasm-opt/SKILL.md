---
name: wasm-opt
description: Applies to any question about wasm-opt or binaryen, and to finding where Wado's codegen leaves size or speed on the table. Read this skill every time, rather than relying on memory of it.
---

# wasm-opt over Wado output

wasm-opt reads a core module, not a component. jco splits a Wado component and
hands back its core module, so the pipeline runs through jco. What wasm-opt then
removes shows what Wado's own codegen could remove.

## Setup

binaryen is not in the mise registry, and mise's `github:` backend gets a 403
from the GitHub API in a cloud session. Download the release tarball instead:

```sh
curl -sSL https://github.com/WebAssembly/binaryen/releases/download/version_133/binaryen-version_133-x86_64-linux.tar.gz | tar xz -C scratchpad
```

## Pipeline

```sh
B=scratchpad/binaryen-version_133/bin
S=scratchpad/wasm-opt
FEATURES=(--mvp-features --enable-sign-ext --enable-mutable-globals
  --enable-nontrapping-float-to-int --enable-simd --enable-relaxed-simd
  --enable-bulk-memory --enable-bulk-memory-opt --enable-call-indirect-overlong
  --enable-exception-handling --enable-tail-call --enable-reference-types
  --enable-multivalue --enable-gc --enable-extended-const --enable-multimemory)
mkdir -p $S
wado compile -Os -f no-wide-arithmetic prog.wado -o $S/prog.wasm
node tools/jco/transpile-released.mjs $S/prog.wasm $S/jco   # → $S/jco/prog.core.wasm
$B/wasm-opt "${FEATURES[@]}" $S/jco/prog.core.wasm -o $S/none.wasm
$B/wasm-opt "${FEATURES[@]}" -O3 $S/jco/prog.core.wasm -o $S/O3.wasm
```

- Make `-Os` the baseline. It is `-O2` with the name section stripped and
  assert messages dropped. An `-O2` baseline counts about 9KB of names that
  wasm-opt drops by default.
- `-f no-wide-arithmetic` is required, since the module is run on V8 (see the
  `jco` skill).
- Name the features explicitly, as an array. Never pass `-all`: it lets wasm-opt emit proposals V8 cannot load,
  compact imports among them.
- The run with no pass (`none.wasm`) re-encodes the module and nothing more,
  so it separates encoding waste from optimization.
- Add `-g` to keep function names for a diff. Measure size without it.

## Reading the difference

`wado-dev-tools` stands in for the wasm-tools CLI (`tools/dev-bin.sh wado-dev-tools <command> <file.wasm>`).

- `objdump` gives the size and count of each section.
- `print --offsets` puts each instruction's byte offset beside it. Use it for
  encoding questions: an instruction takes the bytes up to the next offset.
- `print` gives WAT to diff. A whole-module diff is too large to
  read, so compare per-function instruction counts and opcode histograms with a
  small Node script instead.
- `-O2 --skip-pass=NAME` measures what one pass is worth: the bytes `-O2` grows
  by without it. Passes overlap, so these do not add up to the whole gap.
  Running a pass alone misleads for the `-optimizing` variants, which rerun the
  whole function pipeline on what they touch.

To run the result, copy the jco output directory and replace its
`<name>.core.wasm`. Then run it as the `jco` skill describes. Keep a median of
at least 7 runs per variant, since the spread on a cloud VM is ±15%.
