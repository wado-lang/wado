# Loam — ONNX Models as Wado Modules

`wado-lang:loam` is a Kiln generator that compiles an ONNX graph into a Wado
module ahead of time, and the runtime that module runs on. Each tensor's axes
are named from the graph and checked at build time, so a shape mismatch stops
the build rather than a run. A module runs on the CPU, on a WebGPU device, or
on a PJRT plugin such as XLA's.
[`docs/design.md`](./docs/design.md) holds the design, and
[`TODO.md`](./TODO.md) the roadmap and the known gaps.

## Using Loam

A consumer names Loam twice: as the generator, and as the runtime the
generated module imports.

```toml
[build-dependencies]
"wado-lang:loam" = { version = "^0.0.58" }

[dependencies]
"wado-lang:loam" = { version = "^0.0.58" }
```

A `use` names the model and what to import from it. `type` is `onnx` for a
binary model and `onnxtext` for ONNX's text form, and `generator.options`
fixes what the graph leaves open, such as a batch size:

<!-- {"source": "./example/readme.wado"} -->

```wado
use { CpuBackend, RunError, Tensor } from "wado-lang:loam";
use { Model, N as Batch, X1 as In, Y1 as Out, Weights, compute } from "./mlp.onnxtext"
    with {
        type: "onnxtext",
        generator: { module: "wado-lang:loam" },
    };

fn infer(weights: Weights, x: &Tensor<f32, [Batch, In]>) -> Result<Tensor<f32, [Batch, Out]>, RunError> {
    let mut cpu = CpuBackend {};
    let mut model = Model::new(weights.params(&mut cpu));
    return compute(&mut cpu, x, &mut model);
}
```

The import renames the axes it reads, as any import renames, and a tensor's
axes are part of its type: passing the output where the input is expected is a
compile error.

`hf-tokenizer` imports a Hugging Face `tokenizer.json` as a `Tokenizer`, so a
program reads text in and writes text out without a tokenizer of its own.

### Input a Model Cannot Compute

`compute` always returns a `Result`, so a server answers a bad request and goes
on to the next with the same model. The `RunError` says why there is no output:
the input is longer than the model takes, or a node cannot compute over a value,
as a `Cast` of a string that is no number.

The shapes of the inputs are the caller's to get right. An input whose shape
disagrees with the graph, or with another input, is a bug, and traps.

### Random Numbers

The `compute` of a model that draws random numbers takes one more argument,
`seed`, a `u64`. Under one seed a model computes the same result every time.
Without the argument, every run of the program shares one seed, `DEFAULT_SEED`,
which the host picks as the program starts.

A node with a `seed` attribute draws by that instead, so two nodes of one seed
draw alike. `Sampling` takes such a seed as an operand. At a `temperature` of 0
it draws nothing, and picks the token of the greatest score.

## Examples

`example/` holds programs that run models, from the two-layer MLP above to
GPT-2, Gemma 3 and gpt-oss. Each says how to run it, and a large model's
directory says how to fetch its weights.

```sh
wado run package-loam/example/mlp.wado
wado run package-loam/example/gpt2.wado -- "Hello, my name is"
```

## Where onnxruntime and ONNX Differ

Loam's tests take their expectations from onnxruntime, the runtime models are
deployed on. ONNX's backend node tests carry ONNX's own expectations, and
`mise run loam-onnx-node` runs every one of ONNX 1.23.2's on onnxruntime
1.32.0's CPU provider ([`docs/tools.md`](./docs/tools.md#oracles)). Where the
two disagree, Loam follows onnxruntime, except where onnxruntime's answer
contradicts the specification: there Loam follows the specification. Each
disagreement and its reason follows.

### Different answers

| Cases                                                                   | Reason                                                                                                                                                                                                                                                                                                                                           |
| ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `cast_*_to_{INT4,UINT4,INT2,UINT2}`, `castlike_*` of the same           | The inputs include values outside the target's range, where the specification leaves a float-to-integer cast undefined. onnxruntime keeps the low bits; ONNX's expectation does not.                                                                                                                                                             |
| `dft*`, `stft*`                                                         | onnxruntime computes in `f32`, so an imaginary part that is exactly 0 comes out between 5e-6 and 2e-4, outside the test's absolute tolerance of 1e-7.                                                                                                                                                                                            |
| `attention_4d_causal_fp16`                                              | One element rounds to the neighbouring `f16`.                                                                                                                                                                                                                                                                                                    |
| `attention_4d_with_past_and_present_qk_matmul_bias_{3d,4d}_mask_causal` | The fourth output, `qk_matmul_output` at `qk_matmul_output_mode = 2` ("QK + softcap + bias"), holds no `-inf` where `is_causal` masks: onnxruntime adds `attn_mask` there but not the causal mask. The specification says "Attention bias to be added is calculated based on `attn_mask` input and `is_causal` attribute", so Loam follows ONNX. |
| `maxunpool_export_with_output_shape`                                    | Each value lands short of the flat index into `output_shape` that the specification says it goes to. This contradicts the specification, so Loam follows ONNX.                                                                                                                                                                                   |
| `resize_downsample_scales_{linear,cubic}_align_corners`                 | `align_corners` maps `x_resized * (length_original - 1) / (length_resized - 1)`. onnxruntime takes `length_resized` as the output's whole length, as the specification defines it; ONNX's expectation takes the fractional length the scale gives.                                                                                               |
| `training_dropout*`                                                     | The mask is random, and the two draw from different generators.                                                                                                                                                                                                                                                                                  |

### Cases onnxruntime refuses

| Cases                                                                                           | Reason                                                                                                              |
| ----------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `adagrad*`, `adam*`, `momentum*`, `nesterov_momentum`, `flexattention*`                         | The operators of the `ai.onnx.preview` and `ai.onnx.preview.training` domains are not registered.                   |
| `bitcast_*`, `image_decoder_*`, `roialign_*` (opset 22), `bernoulli*` (`RandomUniformLike` 22)  | No kernel at the opset the case uses.                                                                               |
| `optional_get_element_*`, `optional_has_element_*`                                              | No kernel at opset 28.                                                                                              |
| `quantizelinear*`, `dequantizelinear*`, `onehot_with_bfloat16_values`                           | No kernel at opset 28.                                                                                              |
| `swiglu*`                                                                                       | No kernel for `Swish` at opset 24.                                                                                  |
| `cast*_FLOAT4E2M1*`                                                                             | No `Cast` kernel for `FLOAT4E2M1`.                                                                                  |
| `*_bf16`, `*_bfloat16_expanded`                                                                 | No `bfloat16` kernel for an arithmetic operator the graph uses (`Add`, `Mul`, `Div`, `Expand`).                     |
| `max_{int16,uint16}`, `min_{int16,uint16}`, `pow_types_float32_{uint32,uint64}`, `top_k_uint64` | No kernel for the element type.                                                                                     |
| `gru_batchwise`, `lstm_batchwise`, `simple_rnn_batchwise`                                       | `layout = 1` is not supported.                                                                                      |
| `convinteger_with_padding`                                                                      | A per-channel weight zero point is not supported.                                                                   |
| `attention_4d_diff_heads_mask4d_padded_kv`                                                      | onnxruntime requires the mask's last axis to span the past and the new keys together, and the case's mask does not. |
| `reduce_max_empty_set_bool`                                                                     | `ReduceMax` of an empty `bool` set is refused.                                                                      |

## Tools

`loam gen` prints the module the generator writes, and `loam dump` the checked
graph; [`docs/tools.md`](./docs/tools.md) says how to use them and the
inventory and inspection scripts. [`benchmark/`](./benchmark/README.md) times
Loam's backends against onnxruntime.
