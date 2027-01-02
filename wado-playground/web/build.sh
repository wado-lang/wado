#!/usr/bin/env bash
# Build every generated asset the in-browser playground needs. Idempotent.
#
# Usage: build.sh [--dev]
#
# `--dev` builds the compiler for a test: the dev profile and no wasm-opt, under
# half the release build's time. The module is larger, which only a
# download pays for.
set -euo pipefail

case "${1:-}" in
  "") DEV= ;;
  --dev) DEV=1 ;;
  *)
    echo "usage: build.sh [--dev]" >&2
    exit 2
    ;;
esac

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
WEB="$ROOT/wado-playground/web"
JCO="$ROOT/tools/jco"
WASM_OPT="$JCO/node_modules/binaryen/bin/wasm-opt"
JCO_VENDOR="$JCO/node_modules/@bytecodealliance/jco-transpile/vendor"

cd "$ROOT"

echo "==> installing jco + esbuild + binaryen"
(cd "$JCO" && npm install)

# The playground cdylib also bundles the wado-lsp engine (same wasm32-u-u
# module), so the browser needs no separate LSP build. The VS Code extension
# keeps its own wasip1 stdio build via `mise run build-vscode-lsp`.
#
# Build for size (-Os + LTO, mirroring wado-bundled-libm): the module is large
# and download-bound, and the browser tolerates a slightly slower compiler.
if [ -n "$DEV" ]; then
  echo "==> compiling wado-playground (wasm32-unknown-unknown, dev)"
  cargo build -p wado-playground --target wasm32-unknown-unknown
  cp target/wasm32-unknown-unknown/debug/wado_playground.wasm "$WEB/wado-playground.wasm"
else
  echo "==> compiling wado-playground (wasm32-unknown-unknown, release -Os + LTO)"
  CARGO_PROFILE_RELEASE_OPT_LEVEL=s CARGO_PROFILE_RELEASE_LTO=true \
    cargo build --release -p wado-playground --target wasm32-unknown-unknown

  echo "==> optimizing with wasm-opt -Os"
  "$WASM_OPT" -Os --strip-debug -all \
    target/wasm32-unknown-unknown/release/wado_playground.wasm \
    -o "$WEB/wado-playground.wasm"
fi

echo "==> bundling jco transpileBytes for the browser"
mkdir -p "$WEB/vendor"
node "$WEB/build-jco.mjs"

WADO="$(tools/dev-bin.sh --path wado)"

echo "==> transpiling Marl"
MARL="$(mktemp -d)"
trap 'rm -rf "$MARL"' EXIT
(cd package-marl && "$WADO" build --lib -f no-wide-arithmetic -o "$MARL/marl.wasm")
node "$WEB/build-marl.mjs" "$MARL/marl.wasm"

echo "==> collecting playground examples"
WADO="$WADO" node "$WEB/build-examples.mjs"

echo "==> staging jco runtime assets"
cp "$JCO_VENDOR"/js-component-bindgen-component.core*.wasm "$WEB/vendor/"
cp "$JCO_VENDOR"/wasm-tools.core*.wasm "$WEB/vendor/"

echo "==> done. Serve wado-playground/web/ over HTTP and open index.html"
ls -la "$WEB/wado-playground.wasm" "$WEB/vendor/"
