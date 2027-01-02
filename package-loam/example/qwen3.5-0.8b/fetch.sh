#!/usr/bin/env bash
# Downloads Qwen 3.5 0.8B as onnx-community exports its text model in q4 into
# build/: the weights cpu.wado and webgpu.wado load, and the models and
# tokenizer the oracles run.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p build

REPO=https://huggingface.co/onnx-community/Qwen3.5-0.8B-ONNX/resolve/8fe9dbe3fb39fe902e18df9be84b6a0ac77ae0f6
curl -fL -o build/embed_tokens_q4.onnx "$REPO/onnx/embed_tokens_q4.onnx"
curl -fL -o build/embed_tokens_q4.onnx_data "$REPO/onnx/embed_tokens_q4.onnx_data"
curl -fL -o build/decoder_model_merged_q4.onnx "$REPO/onnx/decoder_model_merged_q4.onnx"
curl -fL -o build/decoder_model_merged_q4.onnx_data "$REPO/onnx/decoder_model_merged_q4.onnx_data"
curl -fL -o build/tokenizer.json "$REPO/tokenizer.json"
if command -v sha256sum > /dev/null; then sha256=(sha256sum); else sha256=(shasum -a 256); fi
"${sha256[@]}" -c - << 'EOF'
8773dcf4858f855bfce13def4356ca17e0bc516a477154496b6ffb6dd6d084dc  build/embed_tokens_q4.onnx
9210b1d26eb14136d3522584d17da14cc5f4b82b6f5607e6d80d59424a8cbe99  build/embed_tokens_q4.onnx_data
cfb338c5112e11e2a123d6d03d8870cd800883ee333ec0a25289482b609a16f8  build/decoder_model_merged_q4.onnx
fb38200610a2206aa4c10f4c5f41c08107e2b0b44968166943b3937a1eb11f84  build/decoder_model_merged_q4.onnx_data
89da80cc6689bef4d90cc1028249436975ffb0814618f1d93c65310e05801a9b  build/tokenizer.json
EOF
