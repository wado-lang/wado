#!/usr/bin/env bash
# One benchmark's rows, each built the way its toolchain would ship it:
# `bash run.sh <benchmark>`, where the directory `<benchmark>` holds
# `<benchmark>.c`, `<benchmark>.rs`, `<benchmark>.wado`, and optionally
# `<benchmark>_linear.wado`. Every Wasm row runs on wasmtime and again on Node.

set -e

BUILD=build
mkdir -p "$BUILD"

WASMTIME=../vendor/wasmtime/target/release/wasmtime

# Every Wasm row runs on one wasmtime, the version Wado embeds, under one set of
# flags. Spectre mitigation is off, as `benchmark/` runs Wado: the native rows
# run unguarded. The GC flags are what `wado run` sets and only reach a module
# that uses GC; the rest enable what a Wado component imports.
WASMTIME_FLAGS="-C cranelift-enable_heap_access_spectre_mitigation=false \
    -C collector=copying -O gc-heap-initial-size=268435456 -O memory-reservation-for-growth=1099511627776 \
    -S p3=y -W gc=y,function-references=y,wide-arithmetic=y,branch-hinting=y \
    -W component-model-gc=y,component-model-async=y,component-model-more-async-builtins=y,component-model-async-stackful=y \
    $WASMTIME_EXTRA_FLAGS"

# The C rows both build with clang, so their gap is Wasm and not a compiler
# change. wasi-sdk's clang, first on the path here, has no native backend.
NATIVE_CC=${NATIVE_CC:-/usr/bin/clang}

RUST_FLAGS="--edition 2024 -C opt-level=3 -C codegen-units=1 -C panic=abort -C strip=debuginfo"

source ../benchmark/wado.sh

b=$1
if [ ! -x "$WASMTIME" ]; then
    echo "wasmtime CLI not found; run 'mise run build-wasmtime' at the repository root" >&2
    exit 1
fi
echo "=== Compiling $b ==="
"$NATIVE_CC" -O3 -o "$BUILD/${b}_c" "$b/$b.c" -lm
rustc $RUST_FLAGS -o "$BUILD/${b}_rs" "$b/$b.rs"
clang --target=wasm32-wasip1 -O3 -msimd128 -o "$BUILD/${b}_c.wasm" "$b/$b.c"
rustc $RUST_FLAGS --target wasm32-wasip1 -C target-feature=+simd128 -o "$BUILD/${b}_rs.wasm" "$b/$b.rs"
# A failed check traps without a message, as C's code has none to give: the
# call that reports one makes the loop around it slower, which measures the
# message rather than the check. No profile, as C and Rust have none.
WADO_FLAGS="-O2 -f bare-asserts -f no-pgo"
wado compile $WADO_FLAGS -o "$BUILD/${b}_wado.wasm" "$b/$b.wado"
# Where the data fits a linear array, a sixth row runs the same Wado program
# over `LinearArray` in place of `List`.
LINEAR="$b/${b}_linear.wado"
if [ -f "$LINEAR" ]; then
    wado compile $WADO_FLAGS -o "$BUILD/${b}_wado_linear.wasm" "$LINEAR"
fi
# On Node, Wado runs as JS that jco transpiles the component to, and V8 has no
# wide-arithmetic, so that build leaves it out.
SUFFIXES=""
[ -f "$LINEAR" ] && SUFFIXES="_linear"
for s in "" $SUFFIXES; do
    n="${b}_wado${s}_node"
    wado compile $WADO_FLAGS -f no-wide-arithmetic -o "$BUILD/$n.wasm" "$b/$b$s.wado"
    node ../tools/jco/transpile-released.mjs "$BUILD/$n.wasm" "$BUILD/$n" > /dev/null
done

echo "=== C (native) ==="
"$BUILD/${b}_c"
echo "=== Rust (native) ==="
"$BUILD/${b}_rs"
echo "=== C (wasmtime) ==="
$WASMTIME run $WASMTIME_FLAGS "$BUILD/${b}_c.wasm"
echo "=== Rust (wasmtime) ==="
$WASMTIME run $WASMTIME_FLAGS "$BUILD/${b}_rs.wasm"
echo "=== Wado (wasmtime) ==="
$WASMTIME run $WASMTIME_FLAGS "$BUILD/${b}_wado.wasm"
if [ -f "$LINEAR" ]; then
    echo "=== Wado (wasmtime, LinearArray) ==="
    $WASMTIME run $WASMTIME_FLAGS "$BUILD/${b}_wado_linear.wasm"
fi
echo "=== C (Node) ==="
node --no-warnings common/wasi.mjs "$BUILD/${b}_c.wasm"
echo "=== Rust (Node) ==="
node --no-warnings common/wasi.mjs "$BUILD/${b}_rs.wasm"
echo "=== Wado (Node) ==="
node common/jco.mjs "$BUILD/${b}_wado_node/${b}_wado_node.js"
if [ -f "$LINEAR" ]; then
    echo "=== Wado (Node, LinearArray) ==="
    node common/jco.mjs "$BUILD/${b}_wado_linear_node/${b}_wado_linear_node.js"
fi
