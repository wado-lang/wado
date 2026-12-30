# Loam TODO

Open work on Loam. [`AGENTS.md`](./AGENTS.md) says how to work here, and
[`design.md`](./docs/design.md) holds the design and names the documents it builds
on. A section name below, such as The Graph Is ONNX, is one of
[WEP: Loam](../docs/wep-2026-09-20-loam.md)'s.

The roadmap is ordered, and each item says what finishing it means. A finished
item leaves this file, and `design.md` states what it built.

## Maintainability

These gaps come before the roadmap. Each is in how Loam is changed, not in what
it runs.

- Adding an operator touches its operand count, the decomposition, the
  element check, the row judgement, the emitter and each backend. Nothing names
  these parts together, so each change finds them by reading.
- `webgpu.wado` holds every WebGPU kernel's shader and dispatch, the largest
  hand-written file in the package by far. Finding where a change goes takes longer than
  writing it.

## Traps over an Input

A generated model traps over some inputs, which
[`AGENTS.md`](./AGENTS.md#traps) forbids. Finished when each gives the caller an
error instead, and tests feed the operators damaged input. ONNX leaves how an
error reaches the caller to the implementation.

- Every call of `stopped` in `src/runtime/` that an input can reach. Among them
  are a `Cast` of a string that is no number, a `OneHotEncoder` whose `zeros` is
  0 over a category the model does not list, and a `SequenceAt` past the ends of
  its sequence.
- A contract or an assertion of a kernel that states something of the input. No
  one has listed these yet. Nor has anyone tested what the operators after an
  `ImageDecoder` do with its empty image.

## Roadmap

The roadmap leads to onnxruntime parity: Loam runs every model onnxruntime's
inference runs, computing what it computes within the tolerance. Training is
out of scope (see Training).

The devices keep in step. An item is finished on `CpuBackend`, `WebGpuBackend` and
`PjrtBackend` alike, the last under the CPU plugin. A run on a TPU is measured
beside the roadmap and holds no item up.

1. A tolerance. What it is is open: for one operator and for a whole model,
   and for a half graph, where onnxruntime computes some operators in f32 and
   others in half. So is how a decoder's token check treats two logits the
   tolerance cannot tell apart. Finished when `design.md` states the tolerance
   and every oracle holds Loam to it.
2. Several outputs per node. Of the core operations only `Split`, `If`, `Scan`
   and `GroupQueryAttention` produce more than one; an operator written as a
   function of them gives each output its definition names. Finished when a node
   of any operator produces each output its definition gives.
3. Every element type. A tensor is held in `f32`, `f16`, `bf16`, `u8`,
   `i8`, `u16`, `i16`, `u32`, `i64`, `i32` or `bool` (see Element types and
   precision), or as strings that the host alone computes over. Any other type stops the build naming it.
   Finished when each operator computes over every type onnxruntime computes it
   over but `double` (see Later): every integer width, the f8 and 4-bit types,
   and strings. Quantization beyond int4 (see Element types and precision) says
   how a block format's type is carried.
4. The operators of ONNX's default domain. The operator tests list the
   ones Loam lowers. Any other operator stops the build naming itself. Each
   group is finished when the operator tests hold each of its operators to
   onnxruntime at every opset version the operator has, over each attribute
   value and edge value ONNX's backend node tests give the operator.
   `mise run loam-onnx-node` writes those cases for reading
   ([`docs/tools.md`](./docs/tools.md#oracles)); no test runs them. Where
   onnxruntime contradicts the specification, as
   [the README](./README.md#where-onnxruntime-and-onnx-differ) lists, the case
   holds Loam to the specification and says why.
   - Numbers a value gives, which only the run knows. Loam refuses the axes of
     any operator, the steps of a `Slice`, the scales of a `Resize` or an
     `Upsample`, the sizes a `Col2Im`, a `CropAndResize`, a `DFT` or a
     `MelWeightMatrix` is given, those of a `Resize` with `antialias` or a
     `keep_aspect_ratio_policy`, and a list whose own length the run counts. The
     run stops where a number is no length but has a meaning of its own: the
     `-1` and the `0` of a `Reshape`, the negative count of a `Pad`, and the `1`
     by which an `Expand` keeps a longer axis. A `CenterCropPad` that only the
     run finds to pad needs an element to pad beside.
   - Indexing and layout: an `Unpack` whose `count` only the run knows does not
     stop at more words than those codes fill, nor at a negative one.
   - Images: `ImageDecoder` over a kind of file that
     [`wado-lang:imager`](../package-imager/TODO.md) does not decode yet, or over
     one whose image takes more than 256 MiB. The image is empty for each.
   - Convolution and pooling: `MaxRoiPool` over an image whose height or width
     only the run knows, and `CausalConvWithState` over a sequence of no
     samples. Loam refuses both. `MaxPool`'s indices list every element of every
     window, so their memory grows with the kernel.
   - Quantization: `DequantizePacked` into a double, which Loam refuses. A
     `DequantizeLinear` with a `block_size`
     before the `MatMul` it feeds is a quantized product, as `MatMulNBits` is,
     and an int4 checkpoint from GPTQ or AWQ then produces the f16 checkpoint's
     output within the tolerance. Loam computes it as the dequantized weight and
     a product.
   - Control flow and recurrence: `Scan` as opset 8 defines it, over a
     batch whose rows have lengths of their own, a `Scan` that stacks an output
     along another axis than the first where its body declares no rank for it,
     and a recurrence whose `Affine` or `ScaledTanh` is given no parameters, for
     which ONNX states no default. Loam refuses the last three. It also refuses
     a `Loop` given neither a trip count nor a condition, which never ends, one
     that carries a tensor whose rank changes, and one in the branch of an `If`
     or the body of a `Scan` whose trip count the build does not know. The host
     runs a loop whose trip count only the run knows, so what it carries crosses
     to the device and back in each run, though its lengths may stay the same.
     Two outputs that such a `Loop` stacks are not known to be of one length.
   - Sequences and optionals: a sequence or an optional read or given by the
     branch of an `If` or the body of a `Scan`, and a `SequenceMap` whose body
     gives one, or a `Loop` that stacks one or carries one whose tensors have no
     rank the build knows. Loam refuses a sequence of tensors of different
     ranks, or one the graph declares of no rank, a map to tensors, and the
     operators on sequences over a sequence of maps. A length a `SequenceMap`'s body gives is
     lost where it is no number the build knows, so two outputs that share it
     are not known to. So are the elements of a shape computed around the body,
     or around that of a `Loop` the host runs, where they are lengths only the
     run knows. A body that computes nothing
     over strings refuses to be given one. A symbol that the declared type of a
     sequence names is not held to the length the rest of the graph gives it.
     Every operator on a sequence ends the program before it, though the build
     may know the tensor it picks. An `Optional` with a `type` has no text form,
     so only a binary model carries one.
   - Strings: a `NonZero`, a `Resize`, an `Upsample`, a `GridSample` or a
     `Col2Im` over strings, and strings that the branch of an `If` or the body
     of a `Scan` gives. Loam refuses them, and a
     `RegexFullMatch` whose pattern Re cannot match, and a `TfIdfVectorizer`
     whose pool holds an n-gram twice, gives two of them one place in the
     output, or holds so many items that an int64 cannot number their n-grams.
     An operator that moves strings, as a `Gather` does, ends the device's
     program, so that the host can read the places it moved.
   - Random numbers: a node that draws them in the body of a `SequenceMap` or in
     the decoder of a search, whose runs nothing numbers, and one that states no
     seed in a model with the `decode` option, whose steps are given none. Loam
     refuses them.
   - Signal processing: a `DFT` whose length only the run knows, or is a
     prime, in less memory than the square of that length.
   - Linear algebra: a `Det` of matrices whose size only the run knows or whose
     extent is over 64, which Loam refuses.
5. The operators of `ai.onnx.ml`. Finished when the operator tests hold each to
   onnxruntime at every opset version the operator has. These Loam lowers in
   part:
   - The models, without the double tensors an attribute may hold, and only of a
     number of features the build knows.
   - The classifiers, without `PROBIT` where two labels share one score, which
     the documentation does not define.
   - `SVMClassifier` without support vectors, of one `rho` for all its labels,
     and without the probabilities of `prob_a` and `prob_b`.
   - `SVMRegressor`, without a `post_transform` where `one_class` is set.
6. The operators onnxruntime defines beyond ONNX. The tests in
   `tests/conformance/operators/` hold the ones Loam lowers. These it lowers in
   part:
   - `GroupQueryAttention`, without a cache of a float 8, one of int4 codes
     whose heads have an odd number of elements, or the scores
     (`output_qk`) beside a windowed cache, whose columns the documentation does
     not place. A `seqlens_k` computed at run time, as from a mask's values,
     bounds each row's keys, which matches onnxruntime for a mask padded on the
     right; a mask with a zero before a one is held to nothing.
   - `MatMulNBits`, without `g_idx` or a prepacked weight.
   - `MatMulNBitsMlp`, `MatMulNBitsQkv` and their forms with adapters, only
     through `silu`, and without a flattened list of scales. The
     documentation states no default for the `epsilon` of `MatMulNBitsQkv`,
     `MatMulNBitsQLoRAMlp` or `MatMulNBitsQLoRAQkv`, so a node of theirs that
     normalizes gives it. Nor does it for the `block_size` and the
     `lora_block_size` of the forms with adapters, `MatMulNBitsQLoRA` among
     them, which a node gives too.
   - `MultiHeadLatentAttention`, without a `scale` of 0.
   - `MoEGroupRouter`, only with every attribute of its routing given, whose
     defaults the documentation does not state.
   - `MoE`, without a sparse mixer. It runs every expert on every token, so a
     token pays for the experts it does not pick, which `QMoE` skips.
   - `PackedSparseAttentionIndexerMerge` compares every two indices of a row to
     find a repeat, and with `append_indices` every one of a query with every
     one of its base, so its memory grows with the product of the two widths.
   - `DynamicSparseAttention`, `GroupQueryAttention` and
     `MultiHeadLatentAttention`, over a buffer the past and the present share
     only where a `total_sequence_length` that the build knows, symbolic or not,
     tells it from a cache that grows. The run stops at any other buffer.
   - `DynamicSparseAttention`, without the validation of `committed_length` and
     `validation_status`, of which the documentation says neither what the
     length is held to nor which error each code is. It states no default for
     `qk_norm_epsilon`, `attention_mode` or `selected_kv_source`, so a node that
     reads one gives it.
   - `PagedAttention`, without a cache of a 4- or 8-bit float, and
     without relative positions beside a rotation, a softcap, the norm of the
     queries and the keys or a `LATENT` cache, whose order the documentation
     does not state. `SparsePagedAttention`, only of the two modes
     `DynamicSparseAttention` has: the documentation does not say whether an
     entry both in the window and selected counts once. Both only where the node
     names the caches they return, since a graph of Loam changes no operand. They
     score each token against every slot of the cache, those of other requests
     too, so their memory grows with the product of the two.
   - `SparseAttentionIndexer` and `PackedSparseAttentionIndexer`, only under the
     policy `qsa`: of `csa` the documentation does not say at which position a
     compressed entry turns. The packed one, without its IndexShare interface, of
     which it does not say what a refused request selects or captures on reuse.
   - `PackedMultiHeadAttention`, without a bias beside a packed query.
   - `Tokenizer`, of no string: the documentation gives `[0]` tokens of the
     shape `[0]`, a rank less than any other output, and Loam `[0, 0]`.
   - `GemmFloat8`, only of floats, though Loam holds the float 8 weight of
     `MatMulBlockQuantizedFp8Weight` as its bits, with
     its `dtype` given, and without its `GELU`: the documentation says neither
     what an absent `dtype` means nor which of the two forms that is.
   - `GatherBlockQuantized`, over a table of bytes alone, quantized along its last
     axis: no tensor of Loam holds 4 bits or a small float, and onnxruntime
     quantizes a table of bytes along no other axis.
   - `FusedConv`, `NhwcFusedConv`, `FusedGemm` and `FusedMatMulActivation`, only
     through `Relu`, `Tanh`, `Sigmoid`, `LeakyRelu`, `HardSigmoid` or `Clip`.
   - `QMoE`, without a weight of 4- or 8-bit floats, a prepacked one, a sparse
     mixer, or a bias of its router, which the documentation does not say is
     added to the logits or to their sigmoid. It skips the experts a token does
     not pick only as a SwiGLU of interleaved gate and up rows over weights of
     2, 4 or 8 bits in blocks, weighed by the softmax of its router: any other
     form runs every expert on every token.
   - `Inverse`, only of matrices whose extent the build knows and is at most 64.
   - `Attention`, `QAttention` and `DecoderMaskedSelfAttention`, without
     `do_rotary`: the documentation does not say which elements of a head it
     turns together, and onnxruntime's CPU refuses it.
   - `QAttention`, without a buffer the past and the present share, since no
     operand says how much of it is past.
   - `MultiHeadAttention` and `DecoderMaskedMultiHeadAttention`, without a bias
     beside a packed key or a query packed by heads.
   - `GatedRelativePositionBias`, without tokens packed by a `token_offset`.
   - `CausalConvWithState`, only over one axis: the documentation does not say
     how it pads the others.
   - `BiasDropout`, `BitmaskBiasDropout` and `BitmaskDropout`, only in
     inference, and the last two without their mask, which packs its bits.
   - `RMSNormRotary`, without a base position for more than one batch that
     `flatten_batch` makes one sequence: the documentation does not say how it
     counts on.
   - `MurmurHash3`, only of float, uint32, int32, int64 and strings: not of
     uint64 or double.
   - `VarlenCausalConvWithState`, without a scale or a skip connection beside a
     kernel that changes by token in other than f32, which the documentation
     does not say where to round.
   - `GatedDeltaNet`, without a `dt_bias` for each key element beside a decay
     for each head, whose sum the documentation does not say how to lay out, or
     tokens on one axis of a length the build cannot divide by the batch.
   - `QuantizeWithOrder`, `DequantizeWithOrder` and `QOrderedGelu`, only where
     the output keeps the input's layout, and `QOrderedLayerNormalization`, only
     over rows and with its `axis` and `epsilon` given, whose defaults the
     documentation does not state. `QOrderedMatMul`, `QOrderedAttention` and
     `QOrderedLongformerAttention` are not lowered: the documentation does not
     say which shape an operand in `ORDER_COL` has, and onnxruntime computes them
     on CUDA alone.
   - `Mamba2Verify`, only with its `epsilon` and `time_step_min` given, whose
     defaults the documentation does not state.
   - `GreedySearch` and `Sampling`, only over a decoder alone, `model_type` 0, as
     onnxruntime runs them. The host runs the loop over the tokens of these and
     of the searches below, so the cache of each layer crosses to the device and
     back for each token. `Sampling` is lowered only without its output
     `filtered_logits`, which onnxruntime leaves null.
   - `BeamSearch` and `WhisperBeamSearch`, only without a `logits_processor`, whose
     values but 0 the documentation does not state. A decoder behind an
     encoder must read one token at a time, and one of `WhisperBeamSearch` not
     the encoder's last states: onnxruntime gives it zeros.
     `WhisperBeamSearch` is lowered only without an `attention_mask`, without
     the scores of its attention (`decoder_output_cross_qk`,
     `cross_qk_layer_head`, `extra_decoding_ids` and the output `cross_qk`) and
     without `non_speech_probs`, of which the documentation does not say which
     token's scores they come from.
   - A float 8, only the E4M3 one that `MatMulBlockQuantizedFp8Weight` reads as
     its weight, and not out of a safetensors checkpoint. Loam refuses any other
     node that reads one, `Cast` and `DequantizeLinear` among them. The
     documentation does not say how `a_scale` rounds: Loam takes a tie to the
     even float and what is past the greatest to it, as ONNX's `Cast` does.
   - A sparse tensor is held as the dense one it stands for, so its memory grows
     with its shape, not with the elements it lists. One whose elements are in
     an external file is not read. `SparseToDenseMatMul`
     scales a product of integers by a whole `alpha`, which onnxruntime
     ignores, and refuses another.

   `NhwcConv` reads its channels last, by its name. Its documentation is
   `Conv`'s, which has them second, and no oracle here runs it.

   The documentation leaves open which bucket of `RelativePositionBias` a
   distance falls in, and how `ComplexMul` and `ComplexMulConj` hold a complex
   number. Nor does it say whether `Irfft`, "the inverse" of a transform whose
   normalization is "not supported", divides by the length. onnxruntime computes
   the four on CUDA alone, where the oracle does not run.

   It leaves open too what the local tokens of `LongformerAttention` read of the
   global ones, by which weights, and what `DecoderAttention` keeps of its cache
   under each of its four flags. onnxruntime computes both on CUDA alone.
   `SpeculativePrefixCommit` writes its result through an address of the host's
   memory, which a graph of Loam has not. The bytes `MatMulFpQ4`, `QuantizeBFP`
   and `DequantizeBFP` read or write are in a format it does not give, and the
   onnxruntime the oracle runs computes none of the three.

   The onnxruntime the oracle runs has no CPU kernel of `GatedDeltaNet`,
   `GatedDeltaNetMixer`, `GatedDeltaNetStateReplay`, `DynamicSparseAttention`,
   `SparseAttentionIndexer`, `PagedAttention`, `SparsePagedAttention`,
   `PackedSparseAttentionIndexer`, `Mamba2Verify` or
   `MatMulBlockQuantizedFp4Weight`, so the cases judge them by a definition
   written from the documentation. It does not say what `qk_l2_norm` makes of a
   head of zeros, which Loam leaves zeros, nor which row of a buffer
   `DynamicSparseAttention` starts an entry shorter than the longest at. Loam
   ends its new rows at the entry's own length, as a `GroupQueryAttention` does.

   `GatherPacked`, `MatMulPacked`, `MoEPacked` and `PackedAttentionProjection`
   read the formats of `docs/PackedWeightFormats.md`, without `IQ1_S`,
   `IQ2_XXS`, `IQ2_XS`, `IQ2_S`, `IQ3_XXS` and `IQ3_S`, which read a codebook,
   and without the `EXL3` and `CPTC` ones, whose order in a tile the
   documentation leaves to the hardware's fragments. `MatMulPacked` and
   `PackedAttentionProjection` decode a weight anew in every run, and
   `MoEPacked` every expert's, picked or not. onnxruntime computes the last
   three on CUDA alone. The documentation leaves these open, which Loam refuses:
   - `MoEPacked` through `situ`, whose formula it does not give, with a gate and
     an up weight fused, whose order it does not say, with a `router_bias`, which
     it does not say is added to the logits or to their sigmoid, or without its
     `k`, its `routing_type` or its `activation_type`, whose defaults it does not
     state.
   - `PackedAttentionProjection` with its dynamic convolution, of which it says
     the shapes alone.

   Finished when the operator tests hold every operator of onnxruntime's
   `docs/ContribOperators.md` to onnxruntime in each form it documents, save
   the operators of training and those that hand a graph to one vendor's runtime,
   such as `EPContext` and `Snpe`, which are out of scope.
7. Shapes the run computes. An output as long as a value the pass computes, as
   `NonZero`'s is, or as a number it is given, as a `Reshape`'s target may be,
   builds ([Lengths the Run Counts](./docs/design.md#lengths-the-run-counts)),
   with these gaps:
   - A tensor one stage hands another goes through the host, though the device
     that runs both holds it.
   - Each stage compiles in the weights it reads, so one that two stages read
     is held twice, and a weight left in a file stops the build.
   - A `decode` option or a past paired with a present stops the build, and the
     module has no `build` that writes its pass into a graph of the caller's.
   - An operator that counts in the branch of an `If` or the body of a `Scan`
     stops the build.

   Finished when such a graph builds and runs, its shapes checked where the run
   computes them.
8. Every model file. Finished when each of these builds:
   - ONNX local functions. The textual format lets a model carry its own
     function definitions and call them as operators, and the grammar covers
     neither, nor the `@name` attribute reference only a function body can
     carry, so a model holding one does not parse. A local function is an
     operator set the model brings with it rather than one Loam knows, which
     the shape algebra has no account of.
   - A branch that declares inputs of its own, a weight of one graph
     named as a tensor another computes, and an attribute holding a list of
     graphs.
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

- `double`. No roadmap item holds it, since an item finishes on every
  device alike and WGSL has no f64, so `WebGpuBackend` cannot compute in one.
  ONNX lets an implementation reject a model it cannot run, and Loam rejects a
  `double` tensor naming it. Finished when `CpuBackend` and `PjrtBackend` compute each
  operator over `double` that onnxruntime does, and `WebGpuBackend` still
  rejects it.

- TPU and WebGPU at their best speed. A pass is a graph built once per shape
  class and compiled for each device: StableHLO through `wado-lang:pjrt` for a
  TPU, Loam's own compiler for WebGPU. See
  [Loam on TPU and WebGPU](./docs/devices.md), whose plan lists the steps left.
  Finished when every step of that plan is.
- Narrowed outputs. A use site can name an output that each call reads at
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
- Decisions. A decision asks a model one question about a state and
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
- A state read by many questions. The state's tokens run once. Each
  question runs only its own tokens, against the state's cache, and leaves
  that cache as it was. Finished when `design.md` records the time several
  questions take against one state of 1,000 tokens as a ratio to the time
  with the state run for each, beside the commands that measured both, and
  each probability lies within the tolerance of the one it gets with the
  state run for it.
- Questions in one pass. The questions on one state run as the rows of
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
- Calibrated decisions. Each kind of question, at each number of options,
  has a temperature that divides the logits before the softmax, so that an
  answer given 0.8 is right about 80% of the time. A temperature keeps each
  question's ranking, so a model's bias toward a label, such as `A`, stays as
  it was. The caller passes the temperatures, and a tool in `tools/` fits them
  from questions with known answers. Finished when `design.md` records, on
  questions held out of the fit, the expected calibration error before and
  after, and for each label how often it is the answer given and how often it
  is the right one. It names the data set and its license.
- A model larger than the guest's heap splits. `onnx_split` writes the
  checkpoint a tensor at a time rather than holding the model. Finished when
  Gemma 4 E2B's export splits and `loam dump` reports its decoder and its
  embedding graph, each refusal naming the operator it stops at.
- Qwen 3.5 0.8B, a decoder whose layers are mostly recurrent. It needs a
  `GroupQueryAttention` that rotates part of each head, from the roadmap. Finished when
  `example/qwen3.5-0.8b/` continues a prompt with the tokens onnxruntime
  picks, under `wado run-webgpu` from onnx-community's `q4` export of the
  text model, with no line that names a layer, and its tokenizer gives the
  ids Hugging Face's gives.
- A table stays where it is stored. A weight that only a `Gather` reads,
  as an embedding is, is prepared as a table whose storage the backend
  chooses, and a pass reads only the rows it gathers. Finished when Gemma 4
  E2B's per-layer embedding, which has more elements than a `List` holds,
  serves its rows with the host holding none of the rest.
- Gemma 4 E2B. Finished when `example/gemma4-e2b/` continues a prompt
  with the tokens onnxruntime picks, under `wado run-webgpu` from
  onnx-community's `q4` export, with no line that names a layer.
- The speed at which a weight reaches the device. `wado run-webgpu` moves
  a checkpoint's bytes from a file into a device buffer through
  `wasi:filesystem` and `write-buffer-with-copy`, and that speed sets what a
  weight the device does not hold costs. Finished when `design.md` records it
  on an RTX 4060 Ti of 8 GB as a ratio to a native program uploading the same
  bytes, with the file in the page cache and out of it, beside the commands
  that measured both.
- Experts loaded ahead. While one layer runs, the nodes that compute the
  next `QMoE`'s `router_probs` from its `input` are applied to this layer's
  `input`, and the experts they pick load before a token routes to them. A
  wrong guess costs a load, never a token. Finished when `design.md` records
  how often gpt-oss-20b's routed experts were already held with and without
  it, and its tokens are unchanged.
- The StableHLO front end. Finished when the MLP exported from JAX checks
  and runs through the same pipeline as its ONNX form.

## Known gaps

The roadmap lists what Loam does not run yet, by kind. A gap below is a limit of
a part already built, and some of them also stop a build.

### Operators

An attribute Loam lowers its operator without stops the read naming it.

An index outside its axis, which ONNX calls an error, is not refused. A gather
or a scatter that flattens the axes it indexes, as `GatherND`, `ScatterElements`
and a linear `TensorScatter` do, then reads or writes another row's element, and
so does a `ReverseSequence` longer than its axis.

A graph that breaks ONNX's type constraints, which ONNX's checker refuses, may
build: an operator computed in one element casts each operand to it, so `Mod`
or a `ScatterND` averaging its updates takes operands of two elements.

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

A `SpaceToDepth` stops the build where the height or the width is a symbol,
since stage 0 cannot show that the blocks times their size fill the axis. A
`dims` option that binds both builds it.

A value `compute` computes from the symbols, an extent or an owed slack, must
fit `i64` with every symbol as large as a length can be, or the build stops. An
input's extents multiply to no more than a list holds, which bounds lengths that
one input carries, but only all of them together: any of them may be 0, and the
rest are then bounded apart. So a `GroupNormalization` over a symbolic height
and width with more than two channels to a group stops the build, whose mean
counts the elements of a group and not the batch.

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
([Half Element Types](./docs/design.md#half-element-types)), so a device whose
f16 arithmetic is faster gains nothing from it. No Kiln option chooses
arithmetic in f16.

Of its decode of Gemma 3's `q4` export
([benchmark](./benchmark/README.md#the-q4-and-q4f16-exports)), the quantized
products take most of the device time (`benchmark/gemma3_270m/profile.wado`).
A norm runs apart from the product it feeds. The `q4f16` export's products
are slower still: each weight rounds to f16 through an emulated conversion.

A tensor is held in `f32`, `f16`, `bf16`, `u8`, `i8`, `u16`, `i16`, `u32`, `i64`,
`i32` or `bool`, and every other element type stops the build naming it. `Pow`
of an integer takes an integer exponent, and a `Gemm` of integers whole
factors; onnxruntime truncates a power by a float. Arithmetic in `double`
and `uint64` is a second instantiation of the same kernels. Wado has a
primitive for nearly every ONNX element type, so what a step adds is kernels
that compute in one, never the mapping.

A `MatMul` or a `Gemm` of integers holds every product before it sums them, so
an `[m, k]` matrix by a `[k, n]` one takes the memory of `m * k * n` elements.

A half graph computes at the precision its exporter chose, and a caller cannot
keep a node's output in f32 instead. An exporter that keeps a softmax or a norm
in f32 says so in the graph; one that does not leaves the rounding to Loam.

No type carries a quantization beyond int4. Block formats are parameterized by
block size, scale representation, and rotation, so the type that carries one
must be parameterized the same way rather than named after a format. f8 is one
of them, since it is never shipped without its scales. GGUF as an input format
waits on that type, and its metadata is a binary key-value block rather than
JSON, so its probe has to parse one to report an extent.

### WebGPU

The WebGPU backend runs `convolution`, `reduce_window`, a running fold, a `sort`
and a `scatter` that folds on the CPU, each downloading its operands. So does a
kernel over an element type other than a float or `bool`, a product with more
batch elements or tiles than one dispatch dimension holds, and an elementwise
kernel, a row kernel or a product whose output outgrows one binding. A model
whose graph alternates the two crosses the boundary at every such node.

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

The backend is a trait, not an effect, because the trait's cost is known to be
zero and the effect's is unmeasured. Whether it should be an effect is open. A
device builds the graph once per shape class, so on one either cost falls only
on a shape class's first call.

### Experts held on demand

- `tests/conformance/held_experts.wado` on an input that is not
  ill-conditioned and that still reaches every product. Its second token moves
  by 1.7e-4 with the order a held pass sums in, so the device tests hold it to
  4e-4 rather than to `LOAM_TOLERANCE`.

### Devices

A `CpuBackend` keeps every weight it is given until it drops: `kept_weight` and `pool`
only add to `CpuBackend.kept`. A model loaded again on the same `CpuBackend` holds its weights
twice in linear memory.

[Loam on TPU and WebGPU](./docs/devices.md#known-gaps) lists the gaps of the
device design.

### Training

Loam is an inference design. An autograd layer over the same shape
algebra is plausible and unowned.
