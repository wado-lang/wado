# Loam's Core IR

This is the design for how Loam reaches every operator onnxruntime runs. Each
ONNX operator becomes a few operations of a small, typed core set as the model
is read. Every analysis after that reads the core operations only. The first
item of [TODO.md](../TODO.md)'s roadmap carries it out.

## Context

ONNX's default domain defines about 200 operators. onnxruntime defines a few
hundred more of its own, and `ai.onnx.ml` adds more again. Loam lowers about 50
of them.

Each analysis Loam runs reads the ONNX operator and its attributes: the list of
operators lowered in `graph.wado`, stage 0's shape rules in `infer.wado`, the
build-time evaluation in `fold.wado`, the rows of `rows.wado`, the padding of
`pad.wado`, the lowering in `lowering.wado`, and the emission in
`emit_ops.wado`. One operator is named in up to seven of them, and each analysis
has a default of its own for an operator it does not name. So an operator added
to some analyses and not to another passes unseen and computes the wrong thing.
Each analysis also reads attributes by name, with the defaults the
specification gives, so a misread attribute is found only by a test that sets
it.

Adding operators this way multiplies the work and the risk alike: each new
operator means a decision in every analysis.

A few operators already take a shorter path. `Gelu`,
`SimplifiedLayerNormalization` and `Clip`, among others, become their function
bodies, as ONNX defines them, so no analysis after stage 0 sees them at all.

## Decision

### Two layers

- The ONNX front end. `OnnxOp` names every operator the specifications define,
  domain-qualified, and the reader refuses a name none defines. For each ONNX
  operator Loam decides one thing: whether it has a decomposition. That is the
  one place an operator Loam does not take is refused. A decomposition reads
  the node's attributes and the element and rank of each operand, and writes
  core operations. It is the only code that reads an ONNX attribute.
- The core IR. `CoreOp` is a `variant` written by hand, a subset of StableHLO's
  operations, each carrying its attributes as typed fields:
  `Reduce(Reduction { reducer, axes, keep })`, `Compare(Comparison)`,
  `Convolution { window }`. The `Graph` trait in `src/runtime/hlo.wado` is
  nearly that set already, so emission maps one to one. Each operation's shape
  rule is written from the StableHLO specification. Every analysis matches
  every operation with no default arm, so a core operation added stops the
  build of Loam itself until every analysis has decided what it does.

The core set grows only where an operator cannot be written in it: a `sort`
for `TopK`, an `fft` for `DFT`, and so on. Each such operation is implemented
by every backend, as the roadmap requires of every item.

### Stage 0 as one interpretation

Stage 0 reads the ONNX nodes in order. Each node is decomposed, and the core
operations it becomes are interpreted at once: each value's element, shape and,
where the build knows it, its elements. The decomposition of the next node then
knows the types of its operands. Folding is this interpretation where every
operand is known, so `Shape` and `Range` fold as core operations, and no rule
of stage 0 or of folding is written for an ONNX operator.

### Composites

An operation whose speed needs a kernel of its own is a composite, as
StableHLO's `composite` is: a method of the `Graph` trait whose default body is
the decomposition, as
[devices.md](./devices.md#a-composite-is-a-computation-no-fusion-reaches)
says, so the decomposition is written once, in the runtime. Emission calls the
methods for a core operation:

- `Attention`: `group_query_attention`.
- `PackedMatMul`: `quantized_product`.
- `PackedGather`: `quantized_gather`.
- `Experts`: the function `mixture_of_experts`, which calls the methods
  `routing` and then `expert_mixture`.
- `SpelledAttention`, GPT-2's attention, which the check makes of its parts
  with `spell_attentions` in `lowering.wado`: `group_query_attention`.

Stage 0 reads a core operation by its shape rule and does not see inside the
methods.

A composite is added where a benchmark shows the decomposition is slow, never
before. Each row below runs one program of `benchmark/` twice, from that
directory, as `mise run` there does:

```sh
wado run-webgpu -O2 --no-spectre-mitigation --dir ../example/gpt2-124m gpt2_124m/gpt2_124m_webgpu.wado
wado run-webgpu -O2 --no-spectre-mitigation --dir ../example/gemma3-270m gemma3_270m/q4_webgpu.wado
```

The second run declines the kernel by an edit made for it alone. For the
quantized composites, `false &&` heads the condition of the kernel call in
`WebGpuBackend`'s `quantized_product` and `quantized_gather`, so each falls
through to its decomposition. For GPT-2's attention, `true ||` heads the
condition that skips a node in `spell_attentions`' loop over `Softmax`, so
the parts stay core operations of their own and emission calls no method. Each figure is the second run's time over the
first's.

| Composite                                  | Program                      | Device                 | Decomposition / kernel |
| ------------------------------------------ | ---------------------------- | ---------------------- | ---------------------- |
| GPT-2's attention                          | `gpt2_124m/gpt2_124m_webgpu` | RTX 4060 Ti            | 2.15                   |
| GPT-2's attention                          | `gpt2_124m/gpt2_124m_webgpu` | llvmpipe (Vulkan, CPU) | 1.03                   |
| `quantized_product` and `quantized_gather` | `gemma3_270m/q4_webgpu`      | llvmpipe (Vulkan, CPU) | 1.69                   |

On `Cpu`, which has no kernel for attention, GPT-2 takes the same time either
way.

`Experts` is a composite for a reason beyond speed. gpt-oss-20b's experts
outgrow the RTX 4060 Ti's 8 GB, so the kernel computes the picks its pools do
not hold on the host. The decomposition reads every pick from a pool, so with
`expert_mixture` and `routing` declining their kernels,
`gpt_oss_20b/gpt_oss_20b_webgpu` stops at a contract instead of running.

### Schemas from the specification

The facts about an operator that the specification states are generated, not
written by hand: its name and domain, its attributes and their defaults, its
operands and outputs, and the opset version each form is available from. Later,
so are its type constraints. The generator reads ONNX's `docs/Changelog.md` and
`docs/Changelog-ml.md` and onnxruntime's `docs/ContribOperators.md`, which
`AGENTS.md` lets Loam read. A node is checked against the form of its version:
an attribute the form does not name stops the read, and an attribute the
decomposition does not read is an error in the decomposition.

### Where a failure is reported

A core operation keeps the ONNX node it came from. Every refusal names that
node and its operator, never the core operation alone.

## The steps

Each step leaves every test passing.

- [x] Decompositions into the operators Loam lowers, which serve as the core
  set for now.
- [x] The forms are generated, and the reader checks each node of a lowered
  operator against its form.
- [x] `OnnxOp` is generated with the forms, and `Node.op` is one.
- [x] `CoreOp` is added with a temporary `CoreOp::Legacy(Node)` case, through
  which every analysis runs as it did. The readers write a `Graph<Node>`, and
  stage 0 a `Graph<CoreNode>`, which every later pass reads.
- [x] The operators move from `Legacy` to core operations one family at a
  time. Each family's ONNX rules in `infer.wado`, `fold.wado` and
  `emit_ops.wado` go with it.
  - [x] Elementwise: `Unary`, `Binary`, `Compare`, `Select` and `Convert`,
    from the arithmetic, `Less`, `Where`, `Cast`, `CastLike` and `Identity`.
  - [x] Reductions: `Reduce`, `ArgMax` and `Softmax`, from `ReduceSum`,
    `ReduceMean`, `ArgMax` and `Softmax`, each axis resolved against the
    operand's rank.
  - [x] Constants and shapes: `Constant`, `ShapeOf`, `Range` and `Fill`, from
    `Constant`, `Shape`, `Range` and `ConstantOfShape`.
  - [x] Regroupings: `Reshape`, `Carry` and `Expand`, from `Reshape`,
    `Flatten`, `Unsqueeze`, `Squeeze` and `Expand`, and the `Unsqueeze` a
    broadcast aligns its operands with.
  - [x] Permutation and selection: `Transpose`, `Concat`, `Gather`, `Slice`
    and `Part`, from `Transpose`, `Concat`, `Gather`, `Slice` and `Split`,
    one `Part` for each output a `Split` names.
  - [x] Products: `MatMul` and `Gemm`, a `Gemm` one operation so that a
    half-precision one rounds once.
  - [x] Convolution and pooling: `Conv` and `MaxPool`, each holding the
    window stage 0 read.
  - [x] onnxruntime's operators: `Attention`, `PackedMatMul`, `PackedGather`
    and `Experts`, from `GroupQueryAttention`, `MatMulNBits`,
    `GatherBlockQuantized` and `QMoE`, each its kernel's operation with the
    attributes stage 0 read.
- [x] `Legacy` is removed.
- [x] The kernels' operations reach composites, `Graph` methods each
  decomposed by its default body.
- [x] A GPU measures whether GPT-2's attention and `Experts` stay composites.
- [x] GPT-2's attention, spelled in parts, becomes the core operation
  `SpelledAttention`.

## Open questions

- Whether the type-level axes that stage 0 names (Axis Identity Is a Type)
  carry through a decomposition unchanged. Each StableHLO operation states how
  its result's axes relate to its operands', which suggests they do; the move
  of the shape family is where it is shown.
