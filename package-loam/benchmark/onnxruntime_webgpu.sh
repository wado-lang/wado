#!/usr/bin/env bash
# The onnxruntime WebGPU arm for the example in $1, of its export $2 where
# given: the oracle's `onnxruntime_webgpu`.
set -e
echo "=== onnxruntime (WebGPU${2:+ $2}) ==="
cargo run --quiet --manifest-path "$(dirname "$0")/../oracle/Cargo.toml" --features webgpu \
    --bin onnxruntime_webgpu -- "$(basename "$1")" ${2:+"$2"}
