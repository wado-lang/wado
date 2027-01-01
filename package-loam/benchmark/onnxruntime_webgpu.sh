#!/usr/bin/env bash
# The onnxruntime WebGPU arm of the benchmark $1, for the example in $2, of its
# export $3 and after the prompt $4, where given: the oracle's
# `onnxruntime_webgpu`.
set -e
source "$(dirname "$0")/../../benchmark/wado.sh"
export=${3#model_}
row "onnxruntime WebGPU${3:+ \`$export\`}" \
    cargo run --quiet --manifest-path "$(dirname "$0")/../oracle/Cargo.toml" --features webgpu \
    --bin onnxruntime_webgpu -- "$1" "$(basename "$2")" ${3:+"$3"} ${4:+"$4"}
