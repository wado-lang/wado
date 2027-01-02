#!/usr/bin/env bash
# Downloads Qwen 3.5 0.8B's tokenizer into build/, for the oracle to run.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p build

REPO=https://huggingface.co/onnx-community/Qwen3.5-0.8B-ONNX/resolve/8fe9dbe3fb39fe902e18df9be84b6a0ac77ae0f6
curl -fL -o build/tokenizer.json "$REPO/tokenizer.json"
if command -v sha256sum > /dev/null; then sha256=(sha256sum); else sha256=(shasum -a 256); fi
"${sha256[@]}" -c - << 'EOF'
89da80cc6689bef4d90cc1028249436975ffb0814618f1d93c65310e05801a9b  build/tokenizer.json
EOF
