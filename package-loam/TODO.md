# Loam TODO

Open work on Loam. [`AGENTS.md`](./AGENTS.md) says how to work here, and
[`design.md`](./docs/design.md) holds the design and names the documents it builds
on. A section name below, such as The Graph Is ONNX, is one of
[WEP: Loam](../docs/wep-2026-09-20-loam.md)'s.

The roadmap is ordered, and each item says what finishing it means. A known gap
says what is missing and what it admits, not how to close it. A finished item
leaves this file, and `design.md` states what it built.

## Roadmap

The roadmap leads to onnxruntime parity: Loam runs every model onnxruntime's
inference runs, computing what it computes within the tolerance. Training is
out of scope (see Training).

The devices keep in step. An item is finished on `Cpu`, `WebGpuBackend` and
`PjrtBackend` alike, the last under the CPU plugin. A run on a TPU is measured
beside the roadmap and holds no item up.

1. [ ] The core IR ([Loam's Core IR](./docs/core-ir.md)). Every ONNX operator
   enters Loam as a decomposition into core operations, and every analysis
   reads core operations alone. Finished when each step of that design is: new
   operators added as decompositions, the schemas generated from the
   specification, the operators Loam lowers moved to core operations, and the
   operators with kernels of their own made composites. The items below add
   operators as decompositions from the first step on.
2. [ ] The ONNX backend node tests. `onnx/backend/test/data/node` is generated
   rather than checked in, so `tests/conformance/` reaches only the whole
   graphs in `pytorch-operator/` and `pytorch-converted/`. ONNX's tooling, run
   as a black box, generates the cases. Finished when `tests/conformance/` runs
   every case, and each one Loam fails is a `#[TODO]` test, so the run counts
   the parity left.
3. [ ] A tolerance. What it is is open: for one operator and for a whole model,
   and for a half graph, where onnxruntime computes some operators in f32 and
   others in half. So is how a decoder's token check treats two logits the
   tolerance cannot tell apart. Finished when `design.md` states the tolerance
   and every oracle holds Loam to it.
4. [ ] Several outputs per node. Only `Split`, `If` and `GroupQueryAttention`
   produce more than one. Stage 0 gives only those three a shape per output.
   `TopK`, `Dropout`'s mask, `MaxPool`'s indices, `LayerNormalization`'s mean
   and inverse deviation, and the recurrent operators name several. Finished
   when a node of any operator produces each output its definition gives.
5. [ ] Every element type. A tensor is held in `f32`, `f16`, `bf16`, `u8`,
   `i64`, `i32` or `bool` (see Element types and precision). Any other type
   stops the build naming it. Finished when each operator computes over every
   type onnxruntime computes it over but `double` (see Later): every integer
   width, the f8 and 4-bit types, and `string`. Quantization beyond int4 (see
   Element types and precision) says how a block format's type is carried.
6. [ ] The operators of ONNX's default domain. `operators_test.wado` lists the
   ones Loam lowers. Any other operator stops the build naming itself. Each
   group is finished when `operators_test.wado` holds each of its operators to
   onnxruntime at every opset version the operator has.
   - [ ] Comparison and logic: `Equal`, `LessOrEqual`, `Greater`,
     `GreaterOrEqual`, `Not`, `And`, `Or`, `Xor`, `IsNaN`, `IsInf`, and the
     bitwise operators. A comparison is an `Expr` step that yields a `bool`, and
     a mask built from one joins the kernel of the `Where` reading it.
   - [ ] Elementwise arithmetic and activations: `Floor`, `Ceil`, `Round`,
     `Sign`, `Mod`, the trigonometric and hyperbolic functions, `Swish`,
     `ThresholdedRelu`, `Shrink`, `Dropout` and `Size`. `Dropout` before
     opset 7 trains where `is_test` is absent, which a decomposition cannot
     tell, since it does not know the opset.
   - [ ] Reductions and scans: `ReduceMax`, `ReduceMin`, `ReduceProd`,
     `ReduceL1`, `ReduceL2`, `ReduceLogSum`, `ReduceLogSumExp`,
     `ReduceSumSquare`, `ArgMin`, `CumSum`, `CumProd`, `LogCumSumExp`,
     `LogSoftmax` and `Hardmax`.
   - [ ] Normalization: `BatchNormalization`, `InstanceNormalization`,
     `GroupNormalization`, `LpNormalization`, `MeanVarianceNormalization` and
     `LRN`.
   - [ ] Indexing and layout: `GatherElements`, `GatherND`, `ScatterND`,
     `ScatterElements`, `OneHot`, `Trilu`, `Tile`, `Pad`, `TopK`, `NonZero`,
     `Compress`, `Unique`, `ReverseSequence`, `DepthToSpace`, `SpaceToDepth`,
     `EyeLike`, `CenterCropPad`, `TensorScatter` and `BitCast`.
   - [ ] Convolution, pooling and images: `ConvTranspose`, `DeformConv`,
     `AveragePool`, `GlobalAveragePool`, `GlobalMaxPool`, `LpPool`,
     `GlobalLpPool`, `MaxRoiPool`, `MaxUnpool`, `Resize`, `Upsample`,
     `RoiAlign`, `GridSample`, `AffineGrid`, `NonMaxSuppression` and
     `ImageDecoder`.
   - [ ] Attention and its parts: `Attention`, `RotaryEmbedding`, `SwiGLU`,
     `GeGLU`, `GroupedMatMul`, `LinearAttention` with each of its update rules,
     and `CausalConvWithState`. The cases cover each with and without a past
     state, the ones that read a second output among them.
   - [ ] Quantization: `QuantizeLinear`, `DequantizeLinear`, `DequantizePacked`,
     `DynamicQuantizeLinear`, `MatMulInteger`, `ConvInteger`, `QLinearMatMul`
     and `QLinearConv`. A `DequantizeLinear` with a `block_size` before the
     `MatMul` it feeds is a quantized product, as `MatMulNBits` is, and an int4
     checkpoint from GPTQ or AWQ then produces the f16 checkpoint's output
     within the tolerance.
   - [ ] Control flow and recurrence: `Loop`, `Scan`, `RNN`, `GRU` and `LSTM`.
   - [ ] Sequences and optionals: the `Sequence*` operators, `SplitToSequence`,
     `ConcatFromSequence`, `Optional`, `OptionalHasElement` and
     `OptionalGetElement`, over the value types they need.
   - [ ] Strings: `StringConcat`, `StringNormalizer`, `StringSplit`,
     `RegexFullMatch` and `TfIdfVectorizer`.
   - [ ] Random numbers: `RandomNormal`, `RandomUniform`, their `Like` forms,
     `Bernoulli` and `Multinomial`, held to onnxruntime by their distributions
     rather than by their values.
   - [ ] Signal processing and linear algebra: `DFT`, `STFT`,
     `MelWeightMatrix`, the window operators, `Einsum` and `Det`.
   - [ ] The losses: `SoftmaxCrossEntropyLoss` and `NegativeLogLikelihoodLoss`.
7. [ ] The operators of `ai.onnx.ml`. Loam lowers none. Finished when
   `operators_test.wado` holds each to onnxruntime at every opset version the
   operator has.
8. [ ] The operators onnxruntime defines beyond ONNX. Loam lowers five, each in
   part:
   - `GroupQueryAttention`, without position ids, interleaved rotation, a
     quantized or windowed cache, a smooth softmax, the scores as an output,
     query and key norm weights, or query lengths. A `seqlens_k` computed at
     run time, as from a mask's values, bounds each row's keys, which matches
     onnxruntime for a mask padded on the right; a mask with a zero before a
     one is held to nothing.
   - `MatMulNBits`, without `g_idx`, a prepacked weight, or zero points in the
     input's float.
   - `GatherBlockQuantized`, over a table of rank 2 gathered along its rows and
     quantized along its columns.
   - `SkipSimplifiedLayerNormalization`, without the mean and the inverse
     deviation training reads.
   - `QMoE`, only as a SwiGLU of interleaved gate and up rows over integer
     weights packed in blocks, routed by an unscaled softmax: without another
     activation or routing, separate gate weights or router weights, a sparse
     mixer, a prepacked weight, or a bit width apart for each projection.

   Finished when `operators_test.wado` holds every operator of onnxruntime's
   `docs/ContribOperators.md` to onnxruntime in each form it documents. The
   first are the ones onnxruntime's transformer optimizer and its generative
   models' builder write: `Attention`, `MultiHeadAttention`,
   `SkipLayerNormalization`, `EmbedLayerNormalization`, `BiasGelu`,
   `FastGelu`, `QuickGelu`, `RotaryEmbedding` (a rotation of part of each head
   by `rotary_embedding_dim` and one by position ids among the cases) and
   `DynamicQuantizeMatMul`.
9. [ ] Shapes the run computes. Stage 0 evaluates `Shape`, so one whose
   operand the build does not know stops the build. `Slice`, `Range` and
   `ConstantOfShape` read their bounds or their shape at build time, so one the
   run computes stops the build as well. So does a `Range` whose delta has a
   sign the build cannot tell, since that decides which way it counts, and an
   operator whose output's extent is a value, as `NonZero`'s is. This is tier
   3, dynamic dispatch: speculative decoding and early exit are data-dependent
   too, and no bucketing covers them. Closing this needs the escalation boundary drawn as a decidability
   question, as Gale's is, rather than as a heuristic. Finished when such a
   graph builds and runs, its shapes checked where the run computes them.
10. [ ] Every model file. Finished when each of these builds:
    - ONNX local functions. The textual format lets a model carry its own
      function definitions and call them as operators, and the grammar covers
      neither, nor the `@name` attribute reference only a function body can
      carry, so a model holding one does not parse. A local function is an
      operator set the model brings with it rather than one Loam knows, which
      the shape algebra has no account of.
    - A branch that declares inputs or initializers of its own, and an
      attribute holding a list of graphs.
    - An `If` output whose branches give it two lengths, read by a node after
      the `If`. Its length is one nothing binds, so the build stops.
    - An initializer the textual format gives a `["location": ...]` list, which
      stops the build naming the tensor. The protobuf form's `external_data` is
      read in place instead, as `design.md` describes.
    - A constant kept in a data file. The build reads a constant, and Kiln
      hands the generator the model alone.
    - A tensor stored past a data file's first 2 GiB. A range into a data file
      fits 32 bits, which each of gpt-oss-20b's seven does.

## Later

Work no roadmap item holds yet. It is unordered.

- [ ] `double`. No roadmap item holds it, since an item finishes on every
  device alike and WGSL has no f64, so `WebGpuBackend` cannot compute in one.
  ONNX lets an implementation reject a model it cannot run, and Loam rejects a
  `double` tensor naming it. Finished when `Cpu` and `PjrtBackend` compute each
  operator over `double` that onnxruntime does, and `WebGpuBackend` still
  rejects it.

- [ ] TPU and WebGPU at their best speed. A pass is a graph built once per
  shape class and compiled for each device: StableHLO through `wado-lang:pjrt` for
  a TPU, Loam's own compiler for WebGPU. See
  [Loam on TPU and WebGPU](./docs/devices.md), whose plan lists the steps, a TPU
  run and many requests at once among them. Finished when every step of that
  plan is.
- [ ] Narrowed outputs. A use site can name an output that each call reads at
  one position per row, and optionally only at some token ids. The call gives
  the positions and the ids. The generated module then computes only those
  values, as `outputs` already cuts the graph to what it reads (see The Graph
  Is ONNX). Picking each row's position moves above every node that works on
  each position alone. The ids pick entries along the head weight's
  vocabulary axis before its product. So the head's cost grows with the
  number of ids, not with the vocabulary, and no pass holds a logit for every
  position and token. Finished when the Gemma 3 example ranks the next token
  from the last position alone, and its logits at given ids lie within the
  tolerance of onnxruntime's at those ids. The `last` option does the first
  half: it fixes the position at the build, as the last one along an axis.
- [ ] Decisions. A decision asks a model one question about a state and
  reads the probability of each answer from one pass, rather than generating
  text. Loam's decision module takes any model that gives narrowed logits,
  and that model's tokenizer. The caller spells the model's chat turns. A
  question is a choice among options, given at run time. A yes-or-no question
  is a choice of two. A score is a choice among the points of a scale, and its
  answer also gives their expected value. Each option is labelled with a
  letter, so a choice holds at most 26. A label's id is the token the letter
  adds when it follows the prompt, so the chat turns decide whether that is
  `A` or ` A`. A letter that adds more than one token, or changes the
  prompt's own tokens, stops the call. The answer is the softmax of the
  logits at the labels. Finished when the Gemma 3 example answers a set of
  questions with probabilities within the tolerance of those onnxruntime's
  logits give.
- [ ] A state read by many questions. The state's tokens run once. Each
  question runs only its own tokens, against the state's cache, and leaves
  that cache as it was. Finished when `design.md` records the time several
  questions take against one state of 1,000 tokens as a ratio to the time
  with the state run for each, beside the commands that measured both, and
  each probability lies within the tolerance of the one it gets with the
  state run for it.
- [ ] Questions in one pass. The questions on one state run as the rows of
  one pass, so the device reads each weight once for all of them. A shorter
  question is padded at its end, and its answer is read at its own last
  token. Every row reads the state's cache, which keeps its batch of one
  rather than being copied for each row. The graph gives the past and the new
  tokens one batch axis, and `compute` checks that the inputs agree on it
  (see Axis Identity Is a Type, Extents Are Values). This item changes that
  check to admit a past of batch one beside n rows. Finished when `design.md`
  records the time n questions take as rows of one pass as a ratio to the
  time they take one after another, for several n and questions of different
  lengths, and each probability lies within the tolerance of the one its
  question gets alone.
- [ ] Calibrated decisions. Each kind of question, at each number of options,
  has a temperature that divides the logits before the softmax, so that an
  answer given 0.8 is right about 80% of the time. A temperature keeps each
  question's ranking, so a model's bias toward a label, such as `A`, stays as
  it was. The caller passes the temperatures, and a tool in `tools/` fits them
  from questions with known answers. Finished when `design.md` records, on
  questions held out of the fit, the expected calibration error before and
  after, and for each label how often it is the answer given and how often it
  is the right one. It names the data set and its license.
- [ ] A model larger than the guest's heap splits. `onnx_split` writes the
  checkpoint a tensor at a time rather than holding the model. Finished when
  Gemma 4 E2B's export splits and `loam dump` reports its decoder and its
  embedding graph, each refusal naming the operator it stops at.
- [ ] Qwen 3.5 0.8B, a decoder whose layers are mostly recurrent. It needs
  `LinearAttention`, `CausalConvWithState` and a `GroupQueryAttention` that
  rotates part of each head, from the roadmap. Finished
  when `example/qwen3.5-0.8b/` continues a prompt with the tokens onnxruntime
  picks, under `wado run-webgpu` from onnx-community's `q4` export of the
  text model, with no line that names a layer, and its tokenizer gives the
  ids Hugging Face's gives.
- [ ] A table stays where it is stored. A weight that only a `Gather` reads,
  as an embedding is, is prepared as a table whose storage the backend
  chooses, and a pass reads only the rows it gathers. Finished when Gemma 4
  E2B's per-layer embedding, which has more elements than a `List` holds,
  serves its rows with the host holding none of the rest.
- [ ] Gemma 4 E2B. Finished when `example/gemma4-e2b/` continues a prompt
  with the tokens onnxruntime picks, under `wado run-webgpu` from
  onnx-community's `q4` export, with no line that names a layer.
- [ ] The speed at which a weight reaches the device. `wado run-webgpu` moves
  a checkpoint's bytes from a file into a device buffer through
  `wasi:filesystem` and `write-buffer-with-copy`, and that speed sets what a
  weight the device does not hold costs. Finished when `design.md` records it
  on an RTX 4060 Ti of 8 GB as a ratio to a native program uploading the same
  bytes, with the file in the page cache and out of it, beside the commands
  that measured both.
- [ ] Experts loaded ahead. While one layer runs, the nodes that compute the
  next `QMoE`'s `router_probs` from its `input` are applied to this layer's
  `input`, and the experts they pick load before a token routes to them. A
  wrong guess costs a load, never a token. Finished when `design.md` records
  how often gpt-oss-20b's routed experts were already held with and without
  it, and its tokens are unchanged.
- [ ] The StableHLO front end. Finished when the MLP exported from JAX checks
  and runs through the same pipeline as its ONNX form.

## Known gaps

The roadmap lists what Loam does not run yet, by kind. A gap below is a limit of
a part already built, and some of them also stop a build.

### Operators

An attribute Loam lowers its operator without stops the read naming it.

### Stage 0

Where no generic signature relates an operation's operands to its result, the
operation takes the axis lists as type parameters and trusts them, as `reshape`
does, and the generated call spells the lists stage 0 computed. A permutation of
three or more axes is one such operation, since each of the `n!` orders is its
own type. So is a product that drops a rank-1 operand's axis or stretches a batch
axis of 1, and an elementwise operand that stretches an axis of 1.

Stage 0 bounds each term of a condition apart, takes a bound past 2^64 as none,
and stops comparing through derived symbols after a fixed number of failures. So
a condition that holds for every input may still be owed, and one false for
every input owed rather than refused.

A derived symbol is read as its operand only where two extents must be equal or
one must be 1, a `Reshape`'s element count and the sum of a `Split`'s parts
among them. Only the difference of the two extents is read, so a derived term
both share owes nothing.

An integer `Div` truncates toward zero, and stage 0 computes it over numbers.
Over a symbol, it stops the build unless the dividend is never negative and the
divisor is a positive number. There truncating rounds down, and a derived symbol
rounds down.

A value `compute` computes from the symbols, an extent or an owed slack, must
fit `i64` with every symbol as large as a length can be, or the build stops.
That bound takes each symbol apart from the others, so it also stops a length
the inputs bound together. `[N, M, 3]` flattened is `3 * N * M` elements, which
no input carrying `N` and `M` on one tensor takes past a list, and still stops
the build.

A `dim_param` spells arithmetic only in the whitespace-separated form The Graph
Is ONNX gives. `past_sequence_length+1` is one opaque name, and so is any
spelling with parentheses or division.

### Graphs and branches

A model exported as two graphs carries its weights twice. GPT-2's decoder and
its decoder with a past each name every weight, so each generated module's
`Weights` holds a copy, and a program running both holds two. The merged export
is one graph and holds them once.

A condition the build knows still compiles both branches.

A join one branch makes holds in the other, since the branches share their
classes. A merged decoder's branch without a past joins its keys with its
queries, so in the branch with one a key and a query are one type, and so are
the mask and the input ids at the boundary.

### Element types and precision

`WebGpuBackend` computes in f32 between the f16s it reads and writes
([Half Element Types](./docs/design.md#half-element-types)), so a device whose f16
arithmetic is faster gains nothing from it. No Kiln option chooses arithmetic
in f16 yet. One would, on a device that offers `shader-f16`, and a graph built
with it would be held to a tolerance rather than to the f32 path's bits.

Of its decode of Gemma 3's `q4` export
([benchmark](./benchmark/README.md#the-q4-and-q4f16-exports)), the quantized
products take most of the device time (`benchmark/gemma3_270m/profile.wado`).
A norm runs apart from the product it feeds. The `q4f16` export's products
are slower still: each weight rounds to f16 through an emulated conversion.

A tensor is held in `f32`, `f16`, `bf16`, `u8`, `i64`, `i32` or `bool`, and
every other element type stops the build naming it. So does a `CastLike`
of a value computed at run, since it converts only a tensor the build knows.
`i64` and `i32` compute `ReduceSum` and the binary arithmetic but `Pow`, and
every other operator over them stops the build. Arithmetic in `double` and the
other integer types is a second instantiation of the same kernels. Wado has a
primitive for nearly every ONNX element type, so what a step adds is kernels
that compute in one, never the mapping.

A half graph computes at the precision its exporter chose, and a caller cannot
keep a node's output in f32 instead. An exporter that keeps a softmax or a norm
in f32 says so in the graph; one that does not leaves the rounding to Loam.

Quantization beyond int4. Block formats are parameterized by block size, scale
representation, and rotation, so the type that carries one must be
parameterized the same way rather than named after a format; f8 belongs here,
since it is never shipped without its scales. GGUF as an input format arrives
with this, not before it, and its metadata is a binary key-value block rather
than JSON, so its probe has to parse one to report an extent.

### WebGPU

The WebGPU backend runs `convolution` and `reduce_window` on the CPU, each
downloading its operand. So does a kernel over an element type other than a
float or `bool`, a product with more batch elements or tiles than one dispatch dimension holds,
and an elementwise kernel, a row kernel or a product whose output outgrows one
binding. A model whose graph alternates the two crosses the boundary at every
such node.

An operation over weights alone runs on every call to `compute`, where
onnxruntime folds it into the weight once. MNIST-12 regroups its last weight
with a `Reshape`.

A kernel reading more buffers than the adapter binds to one shader copies its
operands into one buffer first, so it moves them twice.

Merging attention heads after their transpose is a `reshape` no strides say, so
the device copies it: one dispatch a layer that a view cannot spare.

Products of one input are joined only where each writes its product alone, by
a weight. A projection with a bias after it, as some models give attention's
query, key and value, stays a product of its own. Over more than one row, a
part of a concatenation is strided by the whole product's row, so a `reshape`
merging its rows with an axis after them copies it, as Gemma 3's query and key
normalization over heads does on a prompt.

The weights of one `Joined` or `Paired` product are held on the host together
while the device's copy of them is laid out, since a half fits them only where
it holds every one's values. A load stays a tensor at a time elsewhere.

A buffer crosses the component boundary as a `list<u8>`, which the guest
converts from or to f32 one element at a time, so crossing costs more than the
device's own copy.

No Loam model has run on a phone, and no host runs a Wado guest with
`wasi:webgpu` on one.

Whether the backend should be an effect after all. The trait is chosen because
its cost is known to be zero and the effect's is unmeasured. A device builds the
graph once per shape class, so on one either cost falls only on a shape class's
first call.

### Experts held on demand

- [ ] `tests/conformance/held_experts.wado` on an input that is not ill-conditioned
  and that still reaches every product. Its second token moves by 1.7e-4 with
  the order a held pass sums in, so the device tests hold it to 4e-4 rather
  than to `LOAM_TOLERANCE`.

### Devices

A `Cpu` keeps every weight it is given until it drops: `kept_weight` and `pool`
only add to `Cpu.kept`. A model loaded again on the same `Cpu` holds its weights
twice in linear memory.

[Loam on TPU and WebGPU](./docs/devices.md#known-gaps) lists the gaps of the device
design.

### Training

Loam is an inference design. An autograd layer over the same shape
algebra is plausible and unowned.
