# Gemma 3 (270M)

`gemma3.wado` continues a prompt with Gemma 3's 270M-parameter
instruction-tuned model, whose weights load from the model's data file at run
time:

    package-loam/example/gemma3-270m/fetch.sh
    cd package-loam/example/gemma3-270m
    wado run --collector drc gemma3.wado -- "<start_of_turn>user
    Why is the sky blue?<end_of_turn>
    <start_of_turn>model
    "

With no prompt it continues each prompt `generate.json` records, and says
whether it picks the tokens onnxruntime picks and how long a token takes.

The weights take more than half the heap, which is all the default copying
collector can use, so it runs under `--collector drc`.

`gemma3.wado` is the command line around `model.wado`, which holds the tokenizer
and the model as a library. The model keeps the attention cache between
calls, so a call that extends the last one's ids runs only the new ones.

## On a WebGPU device

`webgpu.wado` continues each prompt `generate.json` records on
`WebGpuBackend`, through the programs the backend compiled for each shape class:
`compute` over the prompt, then `decode`, a step a call and then every step in
one call. It prints what `gemma3.wado` prints with no prompt, and the device
runs and read backs a token takes:

    cd package-loam/example/gemma3-270m
    wado run-webgpu webgpu.wado

## On a PJRT plugin

`pjrt.wado` does the same on `PjrtBackend`. `wado run-pjrt` runs on XLA's CPU
plugin unless `--plugin` or `WADO_PJRT_PLUGIN` names another. On x86-64 Linux
it fetches that plugin the first time; elsewhere, one of the two must name it:

    cd package-loam/example/gemma3-270m
    wado run-pjrt pjrt.wado

`analyzed.wado` compiles the model's programs for a TPU topology, which needs
no TPU, and prints the weights' bytes and what `libtpu.so` reports of each
program (`tools/fetch-pjrt-plugin.sh` prints its path):

    TPU_SKIP_MDS_QUERY=1 wado run-pjrt --plugin libtpu.so analyzed.wado

## The `fp16` export

`fp16.wado` builds `onnx/model_fp16.onnx`, whose weights and computed floats
are all halves. It continues each prompt `generate_fp16.json` records, and says
whether it picks the tokens onnxruntime picks, and how far the logits it picks
the first from are from onnxruntime's. It reads onnxruntime's logits from
`build/logits_fp16.bin`, which `mise run loam-oracle-generate` writes. A file
runs it on each device:

    mise run loam-oracle-generate gemma3-270m
    cd package-loam/example/gemma3-270m
    wado run --collector drc fp16_cpu.wado
    wado run-webgpu fp16_webgpu.wado
    wado run-pjrt fp16_pjrt.wado

`wado run-webgpu fp16_webgpu.wado -- --forgo-shader-f16` computes as a device
without `shader-f16` does. What each prints is in
[Half Element Types](../../design.md#half-element-types).

The oracle writes `generate_fp16.json` beside `generate.json`, and the
logits into `build/logits_fp16.bin`. It also times onnxruntime's WebGPU
provider, so it needs a WebGPU device.

## The `q4` export

`q4.wado` builds `onnx/model_q4.onnx`, whose products and token embedding read
4-bit weights through onnxruntime's `MatMulNBits` and `GatherBlockQuantized`.
Each device keeps those weights packed. It checks its tokens and logits as
`fp16.wado` does, against `generate_q4.json` and `build/logits_q4.bin`:

    mise run loam-oracle-generate gemma3-270m generate_q4.json
    wado run --collector drc q4_cpu.wado
    wado run-webgpu q4_webgpu.wado
    wado run-pjrt q4_pjrt.wado

## The `q4f16` export

`q4f16.wado` builds `onnx/model_q4f16.onnx`: the `q4` export's packed weights
with half scales, and every computed float a half, as in `fp16`. It checks
against `generate_q4f16.json` and `build/logits_q4f16.bin`:

    mise run loam-oracle-generate gemma3-270m generate_q4f16.json
    wado run --collector drc q4f16_cpu.wado
    wado run-webgpu q4f16_webgpu.wado
    wado run-pjrt q4f16_pjrt.wado

## What the build reads

The model is
[`onnx-community/gemma-3-270m-it-ONNX`](https://huggingface.co/onnx-community/gemma-3-270m-it-ONNX)
on Hugging Face at commit `2dbbfdb1b59bd034eb959428c6a7da9dd7ea27f0`, an export
of Google's `google/gemma-3-270m-it` under the
[Gemma Terms of Use](https://ai.google.dev/gemma/terms). The graph uses
onnxruntime's `com.microsoft` operators: `GroupQueryAttention` for attention,
and the `Gelu` and `SimplifiedLayerNormalization` functions.

`model.wado` imports `tokenizer.json` and `onnx/model.onnx` by their URLs,
pinned by their SHA-256. The build downloads them once into Wado's cache. The
graph names its weights in `onnx/model.onnx_data`, at an offset and a length
each, and the build reads none of that file. `Params::load` reads the weights
from it at run time, a weight at a time, through a `FileSource` over `build/`.
A program reaches no file the build read, so `fetch.sh`
downloads the data file into `build/`, which Git ignores, with the model and
the tokenizer the oracles read.

`wado test` skips this directory, since building the model downloads it. Name
a test file to run it once `fetch.sh` has.

- `tokenize.json` is the oracle for the tokenizer: the ids Hugging Face's
  tokenizer gives each of a set of texts. `mise run loam-oracle-tokenize
  gemma3-270m` writes it with the `tokenizers` crate, reading
  `build/tokenizer.json`. `tokenizer_test.wado` checks Loam's against it.
- `generate.json` is the oracle for the model: the tokens onnxruntime picks
  greedily after each prompt, up to the first `<eos>` or `<end_of_turn>`, and
  its time per token on the CPU and on WebGPU, which must pick the same tokens.
  `mise run loam-oracle-generate gemma3-270m` writes it, running
  `build/model.onnx` with onnxruntime and feeding each step the attention
  cache, as `model.wado` does. `generate_test.wado` checks Loam's tokens
  against it:

      wado test --collector drc generate_test.wado
