# Qwen 3.5 (0.8B)

`model.wado` holds the text model of Qwen 3.5 0.8B as a library, from an export
whose weights are quantized to 4 bits. 18 of its 24 layers are recurrent: each
carries a state of fixed size from token to token. The other 6 attend to the
whole text. A file runs it on each device:

    package-loam/example/qwen3.5-0.8b/fetch.sh
    mise run loam-oracle-generate qwen3.5-0.8b
    cd package-loam/example/qwen3.5-0.8b
    wado run -f no-contract-checks cpu.wado
    wado run-webgpu -f no-contract-checks webgpu.wado
    wado run-pjrt -f no-contract-checks pjrt.wado

`wado run-pjrt` runs on XLA's CPU plugin unless `--plugin` names another.

Each continues every prompt `generate.json` records, and says whether it picks
the tokens onnxruntime picks. The prompt's logits are read back for the first
token, and the device picks the rest in one call.

`-f no-contract-checks` drops the checks the default `-O1` makes of each load a
product does. `-O2` takes minutes to compile and runs little faster on WebGPU.

On an AMD Ryzen 7 5700X with an NVIDIA RTX 4060 Ti over Vulkan, each picks
onnxruntime's tokens. Each figure is a first run, which compiles the programs as
it meets them:

| Run                                     | A token, "Hello, my name is" | A token, the France prompt |
| --------------------------------------- | ---------------------------- | -------------------------- |
| `cpu.wado`, as above                    | 1,258 ms                     | 1,253 ms                   |
| `webgpu.wado`, as above                 | 7.0 ms                       | 5.6 ms                     |
| `pjrt.wado`, as above, on the processor | 145 ms                       | 99.5 ms                    |
| onnxruntime on the CPU                  | 41.1 ms                      | 40.2 ms                    |

`CpuBackend` runs on one core, and onnxruntime on every core. [The
benchmark](../../benchmark/README.md#qwen-35-08b) compares Loam with onnxruntime
on WebGPU.

## Two graphs

The export splits the model in two: one graph embeds the tokens, and the decoder
reads the rows it gives. The build
[reads the two as one](../../docs/design.md#a-model-in-two-graphs), so the
device embeds the tokens too, and every step after the prompt runs there in one
loop.

The decoder takes three positions a token: its time, its height and its width.
Text counts all three alike.

## What the build reads

The model is
[`onnx-community/Qwen3.5-0.8B-ONNX`](https://huggingface.co/onnx-community/Qwen3.5-0.8B-ONNX)
on Hugging Face at commit `8fe9dbe3fb39fe902e18df9be84b6a0ac77ae0f6`, an export
of Alibaba's `Qwen/Qwen3.5-0.8B` under the Apache License 2.0. `model.wado`
imports both graphs by their URLs, pinned by their SHA-256, and the build reads
none of the weights. `fetch.sh` downloads those into `build/`, which Git
ignores, with the models and the tokenizer the oracles read.

`wado test` skips the programs, since building one downloads the model. It runs
`tokenizer_test.wado`, which downloads the tokenizer alone.

- `tokenize.json` is the oracle for the tokenizer: the ids Hugging Face's
  tokenizer gives each of a set of texts. `mise run loam-oracle-tokenize qwen3.5-0.8b`
  writes it, and `tokenizer_test.wado` checks Loam's against it.
- `generate.json` is the oracle for the model: the tokens onnxruntime picks
  greedily after each prompt, and its time per token. They are its CPU's:
  onnxruntime's WebGPU provider picks other tokens from one run to the next.
