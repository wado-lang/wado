#!/usr/bin/env bash
# Downloads Gemma 4 (E2B, instruction-tuned) as onnx-community exports Google's
# mobile checkpoint into build/: the weights cpu.wado and webgpu.wado load, and
# the models and tokenizer the oracles run.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p build

REPO=https://huggingface.co/onnx-community/gemma-4-E2B-it-qat-mobile-ONNX/resolve/a7f19b0ab28252b77cea830f52b8290b2479c87d
curl -fL -o build/embed_tokens_q2f16.onnx "$REPO/onnx/embed_tokens_q2f16.onnx"
curl -fL -o build/embed_tokens_q2f16.onnx_data "$REPO/onnx/embed_tokens_q2f16.onnx_data"
curl -fL -o build/decoder_model_merged_q2f16.onnx "$REPO/onnx/decoder_model_merged_q2f16.onnx"
curl -fL -o build/decoder_model_merged_q2f16.onnx_data "$REPO/onnx/decoder_model_merged_q2f16.onnx_data"
curl -fL -o build/tokenizer.json "$REPO/tokenizer.json"
if command -v sha256sum > /dev/null; then sha256=(sha256sum); else sha256=(shasum -a 256); fi
"${sha256[@]}" -c - << 'EOF'
ee1b97a04187ba19a23a8ca1761bcd5f241e37ef9ed29ccedb4c1f15e54ec114  build/embed_tokens_q2f16.onnx
a4e548ba02cabd151b9aea983c0338d8ce80b34b00a02a17a3fff50509f03076  build/embed_tokens_q2f16.onnx_data
c0e72ee12b6715bc968621a09ee695e232f6e5f1190f4fae6d02ba2c5319ddee  build/decoder_model_merged_q2f16.onnx
9b9e8d541335ccdd0226c697882a84a1cb77ac2726ce097e5847589b1e632bcc  build/decoder_model_merged_q2f16.onnx_data
cc8d3a0ce36466ccc1278bf987df5f71db1719b9ca6b4118264f45cb627bfe0f  build/tokenizer.json
EOF
