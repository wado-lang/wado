# Loam Development Tools

## `loam gen` and `loam dump`

`loam gen` runs what the Kiln generator runs, without Kiln, and prints the
module. Only its `#![generated]` header differs, naming `loam` and the files
it read. It is the entry point for profiling the generator. `loam dump` prints
the checked graph: how `build` lowers each node (operations of the graph, an
alias of its operand, or a branch), where each axis took its name from, each
tensor's element type and axes, the constants the graph holds and those stage 0 folded, what each scope
leaves `compute` to check, which lengths the run may pad to a capacity or the
node that refuses one, and whether each row of a batch holds those lengths of
its own or the node that makes the rows share them. The device compiler's
fusion is decided when it runs, so no dump reports it. `--format json` prints the same for a test to
read.

A graph whose pass takes several stages ([design.md](./design.md#lengths-the-run-counts))
becomes several files, so `loam gen` then takes `--output <file>` and writes the
stages beside it: `--output a.wado` writes `a.stage_0.wado` too, and
`a.body_0_1.wado` for the body of a `SequenceMap` or a `Loop`. `loam dump` lists what the
host computes in each stage, a body as the graph is, and what the stage's
program makes, with the padding and the rows of each program.

```sh
wado run package-loam gen --type onnx --options options.json --checkpoint model.safetensors model.onnx
wado run package-loam dump --type onnx --options options.json model.onnx
```

`--type` takes the words a use site's `type` does, and `--options` names a
JSON file holding what its `generator.options` holds.

## Operator forms

`mise run loam-schema` regenerates `src/onnx_op.wado`, `src/schema_forms.wado`
and `src/function/operators.wado`. The first holds `OnnxOp`, a case for each
operator the specifications define. The second holds each operator's form at
each opset version it changed in, written as Wado values of the types in
`src/operator_form.wado`. A form holds its attributes with their kinds and
defaults, how many operands and outputs it takes, and which operands a node may
leave out. The third holds a struct
for each operator, whose fields are its operands, attributes and outputs by
their documented names. A function's body reads its node as that struct, so the
documentation alone says which place an operand has. The task reads ONNX's
`docs/Changelog.md` and `docs/Changelog-ml.md`, and onnxruntime's
`docs/ContribOperators.md`, which it fetches at the commit it pins.
`tools/onnx_schema.wado` writes the first two files, and
`tools/onnx_operators.wado`, which it calls, the third.

The task also regenerates `assets/codebooks/`, the tables the IQ formats of
`DequantizePacked` read, and their license, from ONNX's
`docs/DequantizePacked.md`. `tools/onnx_codebooks.wado` writes them.

The reader stops at an operator `OnnxOp` lacks. It checks each node of an
operator Loam lowers against its form at the model's opset, and stops at an
attribute, an operand or an output the form does not take. A body names every
field of its node's struct, which `tests/schema_test.wado` holds it to.

## Testing

Test outward from the change:

1. The test of the file changed, such as `tests/runtime/recorded_test.wado`.
2. `cargo test --test compute loam` in `wado-run-webgpu/`, for a change
   `WebGpuBackend` runs. It checks each graph against `CpuBackend`, and each operator
   case WGSL settles against onnxruntime.
3. `mise run test-pjrt`, for a change `PjrtBackend` or the StableHLO writer
   runs. It does the same on XLA's CPU plugin, and compiles for a TPU.
4. `mise run -C package-loam check-programs`, for a change to what a program
   calls. It compiles each example and benchmark, which `wado test` leaves out
   where one downloads a model, and it downloads what it lacks.
5. `wado test package-loam`.

The operators alone run on a device through `wado test`, which takes
`--test-name` to run one case:

```sh
wado test -O0 --on "wado run-pjrt" package-loam/tests/conformance/operators/*_pjrt_test.wado
wado test -O0 --on "wado run-webgpu" package-loam/tests/conformance/operators/*_webgpu_test.wado
```

## Oracles

Two suites take their expectations from onnxruntime.
The tests in `tests/conformance/operators/` cover every operator Loam lowers, over
static shapes, with the attributes and edge values where a reading can go
wrong. `semantics_test.wado` covers shape arithmetic over a symbolic length, at
two lengths. `mise run loam-oracle-operators` and `loam-oracle-semantics`
rewrite them: one small model per case and what onnxruntime computes from it.
Where onnxruntime departs from the operator's definition, as `QMoE` does on
`normalize_routing_weights`, the oracle computes the definition instead.

Each suite imports its models through Kiln, so a test file compiles Loam's
runtime once for all of its own. Running each case under `core:eval` instead would
compile that runtime once per case. A model Loam refuses therefore stops the
whole file, and the build's error names it: add a case once Loam lowers its
operator.

The operator cases run on `CpuBackend`, and on each device where its specification
settles them. The oracle groups them in families of like operators, each with
files of its own, since the memory a file takes to compile grows faster than its
cases do. `loam-oracle-operators` also writes `operators/cases/<family>.wado`,
which holds the family's imports. `operators/<family>_test.wado` runs
`CpuBackend`, is written by hand, and gives each case a title. The task fails,
naming the cases that file leaves out, once it has written the rest.
`semantics_test.wado` is written by hand too, its imports included.

On each backend, a case then runs again over damaged inputs: a NaN, a negative
index, the greatest integer. What they give is not compared. The test only holds
the model to [not trapping](../AGENTS.md#traps).

The task writes the devices' tests too, `operators/<family>_pjrt_test.wado` and
`operators/<family>_webgpu_test.wado`. A device is held only to what its
specification settles:

- On WebGPU, the oracle derives a case's tolerance from the accuracy WGSL gives
  each operator's functions.
- On either device, a case whose output moves with the order of its sums, or with
  whether a product is rounded before the sum that takes it, states a tolerance of
  its own. The larger of the two holds.
- WebGPU runs no case fed a NaN, every one of `IsNaN` and `IsInf` among them,
  and compares no element onnxruntime computes as a NaN.
- Neither device runs a case whose rounding decides whether the output is a NaN.

The oracles are `oracle/`, a Cargo workspace of its own on the `ort` crate,
which downloads onnxruntime when it first builds. Each session runs on one
thread: how onnxruntime splits a sum among threads moves its last bits, so a
rewrite on another machine would otherwise move expectations no change touched.
Its build of onnxruntime
rounds a few results a bit apart from Microsoft's of the same version, so a
case's expectations may move by a bit when onnxruntime or the crate moves.

`mise run loam-onnx-node` writes ONNX's backend node tests into
`build/onnx/node/`, one directory per case, holding a `model.onnx` and its
`test_data_set_0/`. Writing them takes Python, so they are only a reference
for choosing the operator cases: no test reads them, and nothing commits them.
uv fetches that Python, and the package's `mise.toml` installs uv. ONNX
builds the cases in memory as its test run discovers them, so
`oracle/onnx_node.py` takes them as a backend does, through ONNX's `Backend`
interface, and runs each on onnxruntime on one thread. The outputs
written are onnxruntime's. `build/onnx/node.txt` says for each case whether
onnxruntime agrees with ONNX's expectation, and `differences.txt` how it
differs. [The README](../README.md#where-onnxruntime-and-onnx-differ) gives the
reason for each, but for `loop16_seq_none`: its output is an optional
sequence, which the task does not compare, so node.txt records it as refused.

`mise run loam-oracle-generate <example>` writes the example's
`generate.json`: the tokens onnxruntime picks greedily, and its time a token on
the CPU and on its WebGPU provider, which must pick the same tokens.
`mise run loam-oracle-tokenize <example>` writes its `tokenize.json` with the
`tokenizers` crate, and `mise run loam-oracle-tiny-gpt2` the expectations of
`tests/models/tiny-gpt2/`.

`mise run loam-ort-inspect <model.onnx> [--dim name=extent]...` reports what
onnxruntime makes of a model: the graph transformers that changed it, where each
node runs, the optimized graph with its inferred shapes, and one profiled run.
`--dim` binds a symbolic dimension before onnxruntime optimizes, so the graph is
the one it runs at that extent.

`wado run package-loam/tools/onnx_inventory.wado <model.onnx>` reports what a model asks of
Loam, from its graph alone: each operator with the attribute values and the
input and output counts its nodes use, the graph's inputs and outputs, and its
weights by element type and by the file holding them. `loam dump` stops at the
first node it refuses, so this shows the rest before the build reaches them.

## Benchmarks

[`benchmark/`](../benchmark/README.md) times Loam's backends against
onnxruntime, in the format of the repository's `benchmark/`. Its README says
how to fetch the models and run it.

`tools/tpu.sh` runs a job on a Cloud TPU VM and deletes the VM afterwards. The
TPU costs money, and `--rehearse` runs the same job on a cheap VM first. The
benchmark's `gemma3-270m-tpu` task runs Loam and JAX through it.
