# Gemma 4 (E2B)

`model.wado` holds Gemma 4's E2B instruction-tuned model as a library, from the
export whose weights are packed in 2, 4 and 8 bits and whose scales are halves.
A file runs it on each device:

    package-loam/example/gemma4-e2b/fetch.sh
    mise run loam-oracle-generate gemma4-e2b
    cd package-loam/example/gemma4-e2b
    wado run -f no-contract-checks cpu.wado
    wado run-webgpu -f no-contract-checks webgpu.wado

Each continues every prompt `generate.json` records, and says whether it picks
the tokens onnxruntime picks. A pass picks its token on the device and reads
back that token alone.

`-f no-contract-checks` drops the checks the default `-O1` makes of each load a
product does. Unlike Gemma 3's, these runs keep the default collector:
`--collector drc` takes longer over a token. `-O2` takes minutes to compile and
runs no faster.

On an AMD Ryzen 7 5700X with an NVIDIA RTX 4060 Ti over Vulkan, both pick
onnxruntime's tokens. Each figure is a first run, which compiles the programs as
it meets them, and onnxruntime's read back the logits:

| Run                               | A token, "Hello, my name is" | A token, the France prompt |
| --------------------------------- | ---------------------------- | -------------------------- |
| `cpu.wado`, as above              | 3,079 ms                     | 3,044 ms                   |
| `webgpu.wado`, as above           | 15.3 ms                      | 12.7 ms                    |
| onnxruntime on the CPU            | 1,962 ms                     | 2,134 ms                   |
| onnxruntime on its WebGPU backend | 41.0 ms                      | 30.6 ms                    |

`CpuBackend` runs on one core, and onnxruntime on every core. Warm, and with
onnxruntime picking on the device too, [the benchmark](../../benchmark/README.md#gemma-4-e2b)
compares the two.

## Two graphs

The export splits the model in two. One graph embeds the tokens: each token's
row, and the row of an embedding each of the 35 layers has of its own. The
decoder reads both. `Model` gathers the rows on the host, whatever backend runs
the decoder, so the embeddings' 1.3 GB stay out of the device's memory.

The decoder takes how many positions' logits to compute, `num_logits_to_keep`.
`Model` passes 1, since only the last position ranks the next token.

## What the build reads

The model is
[`onnx-community/gemma-4-E2B-it-qat-mobile-ONNX`](https://huggingface.co/onnx-community/gemma-4-E2B-it-qat-mobile-ONNX)
on Hugging Face at commit `a7f19b0ab28252b77cea830f52b8290b2479c87d`, an export
of Google's `google/gemma-4-E2B-it-qat-mobile-transformers` under the
[Apache License 2.0](https://ai.google.dev/gemma/docs/gemma_4_license).
`model.wado` imports both graphs by their URLs, pinned by their SHA-256, and the
build reads none of the weights. `fetch.sh` downloads those into `build/`, which
Git ignores, with the models and the tokenizer the oracles read.

`wado test` skips this directory, since building a file of it downloads what it
imports. Name `tokenizer_test.wado` to run it.

- `tokenize.json` is the oracle for the tokenizer: the ids Hugging Face's
  tokenizer gives each of a set of texts. `mise run loam-oracle-tokenize gemma4-e2b`
  writes it, and `tokenizer_test.wado` checks Loam's against it.
- `generate.json` is the oracle for the model: the tokens onnxruntime picks
  greedily after each prompt, and its time per token on the CPU and on WebGPU,
  which must pick the same tokens.
