# Loam Design

[WEP: Loam](../../docs/wep-2026-09-20-loam.md) holds the design up to its
completion, and this file what was built after it. These documents hold a part
each:

- [Loam on TPU and WebGPU](./devices.md): running at the best speed on both
  devices.
- [Loam on WebGPU](./webgpu.md): how a pass runs on a WebGPU device.
- [The Experts on WebGPU](./experts-on-webgpu.md) and
  [Experts on the CPU](./cpu-experts.md): gpt-oss-20b at llama.cpp's latency.
- [Loam Tokenizer](./tokenizer.md): the tokenizer.
- [Runtime Assets](./remote-import.md): files a program reads at run time, not
  settled.

A roadmap item in [TODO.md](../TODO.md) writes its design here when it is
finished. Where it changes a decision the WEP made, it names the WEP's section.

## The Core IR

Each ONNX operator becomes a few operations of a small, typed core set as the
model is read, and every analysis after that reads the core operations only. An
operator is decided once, where it is decomposed, rather than once in each
analysis, so an analysis cannot miss one, and an attribute is read in one
place.

### Two Layers

- The ONNX front end. `OnnxOp` names every operator the specifications define,
  domain-qualified, and the reader refuses a name none defines. For each ONNX
  operator Loam decides one thing: whether it has a decomposition. That is the
  one place an operator Loam does not take is refused. A decomposition reads
  the node's attributes and the element and rank of each operand, and writes
  core operations. It is the only code that reads an ONNX attribute.
- The core IR. `CoreOp` is a `variant` written by hand. Its `Computed` case
  holds a `ComputedOp`, a subset of StableHLO's operations, each carrying its
  attributes as typed fields: `Reduce(Reduction { reducer, axes, keep })`,
  `Compare(Comparison)`, `Conv(ConvWindow)`. The `Graph` trait in
  `src/runtime/hlo.wado` is nearly that set already, so emission maps one to
  one. The other cases are what the build folds (`Constant`, `ShapeOf`), an
  `Attention`, an `If`, and a `Scan`. Once stage 0 holds each fold as a constant, the
  graph's nodes hold a `RunOp`, which has neither `Constant` nor `ShapeOf`, so
  no analysis after it matches one. Each operation's shape
  rule is written from the StableHLO specification. Every analysis matches
  every operation with no default arm, so a core operation added stops the
  build of Loam itself until every analysis has decided what it does.

The core set grows only where an operator cannot be written in it, as `TopK`
cannot without a `sort`. Each such operation is implemented by every backend, as
the roadmap requires of every item.

Whether the type-level axes that stage 0 names (Axis Identity Is a Type) carry
through a decomposition unchanged is open. Each StableHLO operation states how
its result's axes relate to its operands', which suggests they do.

### Stage 0 as One Interpretation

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

- `Attention`: `group_query_attention`. GPT-2's attention, which the check
  makes of its parts with `spell_attentions` in `lowering.wado`, is one too.
- `PackedMatMul`: `quantized_product`.
- `PackedGather`: `quantized_gather`.
- `Experts`: the function `mixture_of_experts`, which calls the methods
  `routing` and then `expert_mixture`.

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
condition that skips a node in `spell_attentions`' loop over `Softmax`, so the
parts stay core operations of their own and emission calls no method. Each
figure is the second run's time over the first's.

| Composite                                  | Program                      | Device                 | Decomposition / kernel |
| ------------------------------------------ | ---------------------------- | ---------------------- | ---------------------- |
| GPT-2's attention                          | `gpt2_124m/gpt2_124m_webgpu` | RTX 4060 Ti            | 2.15                   |
| GPT-2's attention                          | `gpt2_124m/gpt2_124m_webgpu` | llvmpipe (Vulkan, CPU) | 1.03                   |
| `quantized_product` and `quantized_gather` | `gemma3_270m/q4_webgpu`      | llvmpipe (Vulkan, CPU) | 1.69                   |

On `CpuBackend`, which has no kernel for attention, GPT-2 takes the same time either
way.

`Experts` is a composite for a reason beyond speed. gpt-oss-20b's experts
outgrow the RTX 4060 Ti's 8 GB, so the kernel computes the picks its pools do
not hold on the host. The decomposition reads every pick from a pool, so with
`expert_mixture` and `routing` declining their kernels,
`gpt_oss_20b/gpt_oss_20b_webgpu` stops at a contract instead of running.

### Schemas From the Specification

The facts about an operator that the specification states are generated, not
written by hand: its name and domain, its attributes and their defaults, its
operands and outputs, and the opset version each form is available from. Later,
so are its type constraints. The generator reads ONNX's `docs/Changelog.md` and
`docs/Changelog-ml.md` and onnxruntime's `docs/ContribOperators.md`, which
`AGENTS.md` lets Loam read. A node is checked against the form of its version:
an attribute the form does not name stops the read, and an attribute the
decomposition does not read is an error in the decomposition.

### Where a Failure Is Reported

A core operation keeps the ONNX node it came from. Every refusal names that
node and its operator, never the core operation alone. So does a `RunError` from
a step of the host, such as one given a category the model does not list.

### What a Run Returns

Every generated function that runs the graph returns a `Result` whose error is
`RunError`, in a model that cannot fail too. A `Result` costs little beside an
inference, one signature for every model keeps callers alike, and the generator
has no second form to write.

Who chooses what is wrong with an input decides how the run ends:

| Input                                                             | Outcome              |
| ----------------------------------------------------------------- | -------------------- |
| A tensor of another shape than the graph declares                 | A trap: the caller's |
| A length an operation does not take, such as one past the context | `RunError::Length`   |
| An element a node cannot compute from                             | `RunError::Operator` |
| A length past 2^26 that the run computes from an element          | `RunError::Operator` |
| Any other input whose tensors do not fit in memory                | A trap               |

The declared shape is a tensor's rank, its fixed extents and the lengths it
shares by name with other inputs. A cache that holds fewer positions than the
mask says breaks it too. The code that calls the model can keep all of these. A
user of a server chooses the rest: an image of odd height, say, that a graph
halves, doubles and adds to itself. A `room` below 0, or `steps` below 1, is such
a length, since a server may take either from its user. So is an input taken as
a length that is below its least or past 2^26.
Where the specification says what an operator gives, as for an image that does
not decode, the model gives that instead of an error.

The bound on a computed length catches a `Range` or a shape that asks for a list
no memory holds. It is one constant, checked where the length is counted. A
tensor of several such lengths can still exhaust the memory, and so can the
`room` or `steps` of a decoder whose graph states no context: telling
beforehand would take counting what each run allocates.

An integer divided by 0 gives the dividend, and its remainder is 0. ONNX leaves
both open, and StableHLO calls the quotient "an implementation-defined value".
The two are the values WGSL defines. `WebGpuBackend` divides integers on the
host, so it gives them too. Under `PjrtBackend` the plugin chooses.

A call that returns an error leaves the decoder's cache as it was, so the model
takes the next request.

## The Probe

A build names a model's whole checkpoint and reads its header alone, as The
Graph Is the Schema decided. Loam's generator exports `probe`. A `safetensors`
input's extent runs through the end of its header, whose length its first eight
bytes give, so the probe reads those eight. Every other input, a graph or a
tokenizer, is schema throughout, and its extent is the whole file.

A Kiln host serves the probe's stream a range at a time, then reads each input
to its extent and no further, for `generate`, the cache key and the cache check
alike. `wado test`'s result cache and the run's source watch record such an
input as the prefix it is. The protocol is in
[the Kiln spec](../../docs/spec-kiln.md#the-probe).

What a build reads of the checkpoint `tools/onnx_split.wado` writes for each
model, counted with `strace -f -y -e trace=read,pread64` over
`wado check [--no-cache]` of a module naming it, summing the reads of the
`.safetensors` file:

| Checkpoint     | File size     | Build that runs the generator | Build that hits the cache |
| -------------- | ------------- | ----------------------------- | ------------------------- |
| GPT-2 (124M)   | 652,163,888   | 15,160                        | 15,152                    |
| Gemma 3 (270M) | 1,139,529,588 | 28,016                        | 28,008                    |

A build that runs the generator reads the eight bytes the probe asks for, then
the header.

### The examples

`example/gpt2-124m/` and `example/gemma3-270m/` import the model Hugging Face
publishes by its URL, pinned by its SHA-256, and read its weights in place as
[Weights read in place](#weights-read-in-place) says. Nothing is split or
committed. A program reaches no file its build read, so each `fetch.sh`
downloads the file the weights load from. Building a model downloads it, so
`wado test` leaves the files naming one out.

## Inferred Axis Names

Every axis takes its name as
[WEP: Loam § Axis Names Are Inferred From the Graph](../../docs/wep-2026-09-20-loam.md#axis-names-are-inferred-from-the-graph)
says, which also settles which name a class takes where several reach it.
MNIST-12, the tiny GPT-2's three graphs, GPT-2 (124M) and Gemma 3 (270M) all
build from the graph alone, and Loam takes no option that names an axis. An
example that wants a word of its own renames the axis where it imports it.
`loam dump` opens with the axes, each beside where it took its name: a
`dim_param`, or the tensor and position it was minted from.

## The Decoder's Cache

`Cache<Bk>` is built as
[WEP: Loam § A Decoder's Cache Is One Value](../../docs/wep-2026-09-20-loam.md#a-decoders-cache-is-one-value)
decided, but for two departures.

The WEP stops the build at a past no present pairs with, or the reverse. Such
a tensor is not a mistake in the export: a decoder's encoder keys are pasts
that no step replaces, and `past_sequence_length` is a past of one number. So
only the names that pair are the cache, and the rest stay inputs and outputs.
The `cache` option pairs them by name in place of the convention, and stops the
build at a name that is no input or no output.

The WEP's `Cache::empty(&mut backend)` takes nothing but the backend. Most
exports leave the batch open, so `empty` also takes the length of each axis the
graph leaves open beside the past's own, as
`Cache::empty(&mut backend, batch_size)`. A graph whose `dims` fix every such
axis keeps the WEP's signature.

`compute` retains the cache before it begins. A caller that drives `build`
itself calls `retain_fields(&mut backend, &cache)` there.

## Lengths the Run Counts

`NonZero`, `Compress`, `Unique`, `NonMaxSuppression` and their like return a
tensor as long as a value they compute. A device compiles a program for extents
it is given, so Loam ends the program there and starts another.

The operator puts the elements it keeps first, in a tensor as long as they could
ever be, and counts them. The core operation `Kept` cuts that tensor to the
count. The length it leaves is a symbol of its own, so two tensors cut by two
counts are of two axes. A condition between the two is checked where a stage
reads both, as one between two inputs is.

A length may also be a number the graph is given or computes, as the target of a
`Reshape` or a search's `max_length` is. The host operation `Length` makes a
counted length of each number an operator reads as one, and the operator is given
those symbols in place of its operand. A list joined of numbers the build knows
and numbers it does not keeps the ones it knows. A `Range` over a bound only the
run knows is as long as the host counts too, so a `Slice` between such bounds
gathers the positions of one, and a function that computes with a length reads
the extent of one. A counted length that must equal a number owes that it does,
since no caller's `dims` could bind it.

An input that is itself such a number, as a model's count of the logits to keep
is, needs no stage of its own: the run knows it before the pass begins. Loam
takes it as a length, like an input's extent, where the graph names a dimension
after it and the pass is then one program. The caller still passes the number.
It is 0 or more, or 1 or more where a `Slice` counts that many from the end.

`Kept` is one of the host operations, `HostOp`, which no device computes.
`Image` is another: the host decodes a file into an image, by `wado-lang:imager`,
and counts its height and its width.
`stages.wado` cuts the graph at them. A stage is the host operations whose
operands are held, and then a program of every device operation that can run
after them, so cuts that do not read one another share a stage. A cut no output
reads is dropped, by its elements and by its length alike, and the pass then
stays one program. The generator writes a module for each program, and an entry
module whose `compute` runs the stages in order: it computes the host operations
over what the programs before returned, and hands the results on. A stage's
program is kept by the extents it is given, as any pass's is, so a run that
counts what an earlier one did compiles nothing.

The other way is a buffer of the longest length and a count beside it, carried
through every operation after. It keeps one program, but each kernel then
computes over elements nobody kept, and each reduction, product and softmax
needs a mask. A stage boundary costs one read of the device instead, and leaves
every other operation as it is.

### Strings, Sequences and Optionals

The operators on strings are host operations too, since no device holds a
string. A program may still read how long a tensor of strings is, so it takes a
bool tensor of the same extents in its place, `outline`. A function over strings
or labels computes over their places in a list: a `CategoryMapper` turns a string
into a place ahead of the body, or a place into a string after it. An operator
that moves elements without reading them, as a `Gather` does, moves the places
of its strings the same way, and place 0 is the empty string a `Pad` fills with.

The patterns of the operators on strings are RE2's, which `re2.wado` writes in
the syntax `wado-lang:re` matches at build time.

So are the operators on sequences and optionals. A sequence is a list of tensors
of one element type and rank, and an optional is an `Option`, in `compute`'s
signature as in the stages between. The build knows a `Holder` of each: the
extents its tensors share, and none along an axis where they may differ. A
tensor taken out has a counted length along such an axis, as a cut one has. In
the type of a tensor that stays in a sequence, the axis is `Each`.

A holder has no shape in the checked graph, so an operator on tensors cannot
read one for a tensor. `holder_ops.wado` names the operators that read them, and
the build refuses one given to any other.

A map is held as a sequence is, a `Holder` of single elements by int64 or string
keys, and `map_ops.wado` names what computes over one.

The samples of a `SequenceMap` differ in their lengths, so no one program
computes them all. Its body is a model of its own, compiled as the graph is, and
the host runs it once for each sample. What the body reads around it is an input
of that model, or a constant or a weight of its own where the build knows it.

A `Loop` runs its body the same way, each run over what the last one left, until
its count or its condition ends it. What it carries may grow in each run, so the
build looks for the lengths that every run keeps, and leaves the others open.
Where the build knows the count, each run keeps every length, and the body needs
no step of the host, the loop is a `Scan` over the numbers of its runs, which a
device runs whole.

`GreedySearch`, `Sampling`, `BeamSearch` and `WhisperBeamSearch` are functions
whose bodies hold such a loop. The decoder the model gives reads the prompt once
ahead of the loop and one token in each run. An encoder before it runs once,
ahead of the loop too. Their nodes are the model's own, so a body holds nodes of
two kinds: the core ones the function writes, and those of a graph of the
model's, which are expanded in turn.

## Random Numbers

A random number is a function of a key and of its place in the tensor, so a
draw keeps no state. The function is SplitMix64, whose stream of a key any
place can be computed in alone. It is int64 arithmetic, so every backend draws
the same words, and what follows, such as the logarithm of a normal number,
differs by its rounding.

The key of a node starts at the seed of the run and splits by which of the
graph's drawing nodes it is, or starts at the seed the node states. Either way
it then splits by the number of the run of each loop around the node. So nodes
without a seed draw apart, two of one seed draw alike, and no run of a loop
repeats another. `random.wado` gives each node these operands ahead of shape
inference. The number of a `Loop`'s run is its body's first input, and a `Scan`
is given a state that counts its own.

The seed of the run is an input of the graph like any other, so stages and
bodies hand it on as a tensor. Only the `compute` a program calls takes it as a
number.

`Multinomial` and `Sampling` pick a class by the greatest of its logarithmic
chances, each with a number of Gumbel's distribution added. `Sampling` takes the
documentation's reading in two places where onnxruntime does otherwise. Without
a `top_p` it cuts no token, where onnxruntime cuts them all and draws each alike.
Its `presence_penalty` weighs the tokens the mask marks, where onnxruntime weighs
token 0 of the first row once for each mark.

## Weight Sources

[WEP: Loam § The Graph Is the Schema, the Checkpoint Is Data](../../docs/wep-2026-09-20-loam.md#the-graph-is-the-schema-the-checkpoint-is-data)
gives the loader one `ByteList`. A model larger than the guest's memory cannot
be one, so the loader reads from a source instead, a range at a time:

```wado
Params::load<affine Src: WeightSource>(backend: &mut Bk, source: &Src) -> Result<Params<Bk>, LoadError>
```

`WeightSource` reads a byte range of a file, by the name the build gave it, and
says how long a file is. The generated module names every file it reads, so one
model may spread its weights over several, and the loader holds one weight's
bytes at a time. Before any weight is read, each file is checked: a
safetensors file's header, and its length against the last byte the header
places a tensor in; a model file's length; and an external data file's length
against the last byte the graph places in it. So a file that is missing or too
short stops the load before a weight reaches the device. An error names the
file, and the tensor where one is to blame.

A weight reaches the backend as a `HostWeight`: its element kind, its extents,
and the little-endian bytes the checkpoint stores, in linear memory. Each
backend lays its copy out from those bytes. `PjrtBackend` uploads them as they
are, and an f32 weight as bf16 where every value's low half is zero.
`WebGpuBackend` builds its matrix layout, packed in a half where one holds every
value, by reading values from the bytes. `CpuBackend` keeps the bytes, as a device
keeps its copy, so a model's weights need not fit the GC heap beside what a
pass computes. A reshape decodes nothing, a gather the rows it takes, and any
other operation the whole weight, for as long as it reads it. A float or bool weight reaches a
device with no GC list on the way; WebGPU decodes a `u8` or `i64` one and keeps
it as `keep` does.

A `CpuBackend` reads only the weights it keeps, as a device does, so a model's
`Params` and the `compute` that reads them take the same `CpuBackend`.

`tests/conformance/large/` shows a checkpoint larger than the guest loading. It writes
80 MiB of weights over two shards, a chain of permutations that move each
element where no other order of them would. Under `--max-memory 32m` the chain
loads onto `WebGpuBackend` and `PjrtBackend` and runs with every output in
place. `CpuBackend`, which keeps the weights whole in linear memory, loads them from
the same `FileSource` with no limit and runs out of memory under it. The
runners' tests run it.

Two sources come with the runtime. `FileSource { dir }` reads the files of a
directory, a range at a time. A `HashMap<String, ByteList>` holds each file
whole, by name, for a model small enough to hold or bytes embedded with
`#include_bytes`.

A build whose graph lacks a weight's data and is given no checkpoint knows no
file to read it from, so the module has no `load`, and the caller builds
`Weights` itself.

## Sharded Checkpoints

A large model is published as several safetensors files beside an index, in
Hugging Face's format: `model.safetensors.index.json` holds a `weight_map` from
each tensor's name to the file holding it. A use site gives the index and the
shards as inputs, the index under `type: "safetensors-index"`:

```wado
use { Model, Params, compute } from "./model.onnxtext" with {
    type: "onnxtext",
    generator: {
        module: "wado-lang:loam",
        inputs: [
            { path: "./model.safetensors.index.json", type: "safetensors-index" },
            { path: "./model-00001-of-00002.safetensors", type: "safetensors" },
            { path: "./model-00002-of-00002.safetensors", type: "safetensors" },
        ],
    },
};
```

The index decides where each tensor is, so a tensor is looked up in its own
shard alone. The index's probe extent is the whole file, as a graph's is, and
each shard's is its header. A build refuses:

- two indexes, or several checkpoints with no index;
- an index that places a tensor in a path rather than a file name, since a
  shard sits beside its index;
- a tensor the graph leaves to the checkpoint that the index places in no
  shard;
- a shard whose file name the index never names, or two shards of one name;
- a tensor whose shard is not given, naming the shard.

Each tensor is then checked against its shard's header as against a single
file's, and a disagreement names the shard.

The generated module carries the placement, so the loader reads no index. It
reads each shard from the source under the file name the index uses.

`tools/onnx_split.wado --max-shard-bytes <n>` writes the shards and the index.
It fills each shard in the graph's order up to `n` payload bytes, and a tensor
larger than that goes alone.

### Weights read in place

An exporter writes a model past protobuf's 2 GiB as a graph whose initializers
name an external data file, each weight at an offset and a length in it. Hugging
Face publishes such a model as it is, so reading the file in place spares a
consumer the split into a checkpoint. The graph alone is the use site's file:

```wado
use { Model, Params, compute } from "./model.onnx" with {
    type: "onnx",
    generator: { module: "wado-lang:loam" },
};
```

The build reads no byte of the data files. It takes each weight's file and
range from the graph, checked against the weight's shape, so the generated
module carries them, and the loader reads each weight from its file. The
weights may be spread over several files. A file shorter than a range is a
`LoadError` naming the tensor and the file. A build refuses a weight with no
length, a range past what a module can address, and a checkpoint given beside
them. `tools/onnx_split.wado --external-data` writes a model this way.

A model under 2 GiB is published with its weights in the protobuf, each in a
`raw_data` field. `embed: false` in the options leaves them there: the build
records where each weight's `raw_data` sits, and holds no payload it does not
read. The loader reads the model file itself, under the name the build read it
by, and checks its length against the one the build read before reading a
weight.

## A Model in Two Graphs

An exporter may split a model in two: one graph embeds the tokens, and the
decoder takes what it gives. A use site names the decoder, and gives the graph
that feeds it among the inputs:

```wado
use { Model, Params, compute } from "./decoder.onnx" with {
    type: "onnx",
    generator: {
        module: "wado-lang:loam",
        inputs: [{ path: "./embed_tokens.onnx", type: "onnx" }],
    },
};
```

The build reads the two as one graph, so `compute` takes the tokens, one
`Params` holds both graphs' weights, and a backend computes the embedding with
the rest.

- An output of the feeding graph goes where the decoder has an input of its
  name. Both must declare it alike, a dimension's name included.
- An input both declare is one input, and a dimension of one name is one length.
- Any other name the two share stops the build, and so does a domain they import
  at two versions.
- Files of weights are found by name alone, so graphs in two directories whose
  files share a name stop the build too.

A table too large for the device stays a graph of its own, as Gemma 4 E2B's
does: the host runs it on `CpuBackend`, and hands its rows to the decoder.

## Half Element Types

A graph's `float16` and `bfloat16` tensors are `f16` and `bf16` on every device,
as
[WEP: Loam § Wado Stores a Half, a Device Computes In It](../../docs/wep-2026-09-20-loam.md#wado-stores-a-half-a-device-computes-in-it)
decided, with one departure on `WebGpuBackend`.

The WEP has a device with `shader-f16` compute in f16. `WebGpuBackend` reads
and writes f16s there, but computes in f32 between the two. A kernel widens
each half it reads, computes in f32, rounds what it stores with `to_f16`, and
stores the f16. A device without the feature reads two halves from each `u32`
and stores the rounded value as an f32. Both paths compute in f32. A product
whose operand holds halves reads two elements a word, which sums in another
order, so the two paths' results can differ by a rounding. Arithmetic in f16 would be faster on some devices, and would hold
the results to a tolerance instead. bf16 has no WGSL type, so it takes the f32
path on every device.

| Holds            | With `shader-f16` (f16) | Without, or bf16                     |
| ---------------- | ----------------------- | ------------------------------------ |
| A weight         | `array<f16>`            | two halves to a `u32`                |
| What it computes | `array<f16>`            | f32s, each equal to its rounded half |

`forgo_shader_f16` makes a backend compute as a device without the feature
does, so one device tests both paths.

A node of halves that takes several steps computes them in f32 and rounds its
result once, on every device: a mean, a softmax, an attention with its rotary
embedding, a normalization, a `Gelu`, and a `Gemm` or `Conv` through its scale
and bias. A step
rounded on the way would turn a value past a half's range into an infinity
that the next step could have brought back.

On the CPU, onnxruntime computes the float16 nodes of Gemma 3 (270M)'s `fp16`
export in f32. Loam rounds each node's result to f16, as the graph says, so
its logits sit apart from onnxruntime's while the tokens match. Each row is the
largest deviation of the first token's logits, on an NVIDIA RTX 4060 Ti over
Vulkan and on XLA's CPU plugin. Every row picks onnxruntime's tokens.

| Run, in `example/gemma3-270m/`                           | "Hello, my name is" | The France prompt |
| -------------------------------------------------------- | ------------------- | ----------------- |
| `wado run --collector drc fp16_cpu.wado`                 | 0.0625              | 0.109375          |
| `wado run-webgpu fp16_webgpu.wado`                       | 0.09375             | 0.1484375         |
| `wado run-webgpu fp16_webgpu.wado -- --forgo-shader-f16` | 0.125               | 0.1484375         |
| `wado run-pjrt -O2 fp16_pjrt.wado`                       | 0.109375            | 0.078125          |

onnxruntime's greedy pick leads the next logit by as little as this, over every
step of every prompt, so a deviation above can exceed a pick's lead:

| Run                                         | Smallest lead |
| ------------------------------------------- | ------------- |
| `mise run loam-oracle-generate gemma3-270m` | 0.03125       |

## The Tolerance

Loam's outputs lie within 1e-3 of onnxruntime's, relative to the largest finite
element of the output. One tolerance holds for every operator, element type and
backend, and for two paths of Loam's own. `src/runtime/compare.wado` states it.

The tests look for a wrong formula, not for the size of a rounding. A bound for
each operator would have to be kept up as kernels change, and would say nothing
more about whether the formula is right. So the tolerance is wide enough for a
rounding to f32 or to f16. Two neighboring `bf16` are up to 7.8e-3 apart, so a
`bf16` output has to round to the element onnxruntime's does.

- The largest element sets the scale, so a sum that cancels to nearly 0 may be
  off by the rounding of its terms, while an output of small elements is still
  held to 1e-3 of them.
- An element far below the largest is not checked. A case that is about small
  elements feeds nothing that gives a large one beside them.
- Where two formulas part by less than the tolerance, a case feeds inputs where
  they part by more. The two forms of `Gelu` part by more than 1% from -2.5 down,
  so a case of each feeds only such elements.
- An operator that rounds no element it outputs, such as a `Gather`, is held to
  onnxruntime's bits.
- A decoder in `example/` picks the tokens onnxruntime picks. Its run prints how
  far its logits are from onnxruntime's, and holds them to nothing.
- An expert the host computes is held to 1e-2, since the host quantizes its
  activations to 8 bits on purpose.

WGSL lets a device err by more than 1e-3 where a case feeds `Tan` 1.5: by 8e-3.

## NaN

What an operation computes from a NaN is host-defined, in the sense of Wado's
[behavior classes](../../docs/spec-overview.md#behavior-classes). Loam writes
no code to make a NaN compute alike on every backend, since that code would
slow every run for a path a model in production does not take. So one
generated module may compute differently from a NaN on each backend:

| Backend         | What a NaN operand gives      | Fixed on one host              |
| --------------- | ----------------------------- | ------------------------------ |
| `CpuBackend`    | what IEEE 754 gives           | yes                            |
| `PjrtBackend`   | what IEEE 754 gives           | yes                            |
| `WebGpuBackend` | any value of the element type | no: each evaluation may differ |

`CpuBackend` computes with Wado's IEEE 754 operations, such as `ieee754_max`, which
gives a NaN where either operand is one. `PjrtBackend` computes StableHLO, whose
`maximum` and `minimum` are IEEE 754's. WGSL lets an implementation assume that
no NaN is present while a shader runs. Where one is, the result is an
indeterminate value: an arbitrary value of the type, which may differ at each
evaluation.

## Quantized Weights

onnxruntime's `MatMulNBits` and `GatherBlockQuantized` read weights packed 2, 4
or 8 bits to a value, in blocks that share a scale and a zero point. A
quantized weight is the tensors the operator takes: the packed `u8`, the scales
and the zero points. The bit width and the block size are attributes of two
`Graph` composites, `quantized_product` and `quantized_gather`, so the weight
has no type of its own.

Each composite's decomposition is its meaning. `Graph` has no bitwise
operation, so it unpacks a byte by division: the low bits first, as
onnxruntime packs them. A block without a zero point is centered on
`2^(bits-1)`. A gathered index past either end of the table, after one wrap
from the end, gives a row of zeros, which onnxruntime gives as well.

A product is as exact as its input's float, whatever `MatMulNBits`'s
`accuracy_level` permits. At level 4 onnxruntime's CPU quantizes the input to
int8, so the oracle runs a model without the attribute, as `exact` in
`oracle/src/edit.rs` writes it.

No device unpacks a weight when it loads.

- `CpuBackend` reads the weight where linear memory holds it, and dequantizes a
  row at a time in 128-bit SIMD. It rounds a value to a bf16 in a bf16 graph. In
  an f16 graph a value stays an f32, so it parts from the decomposition's by the
  rounding to the half.
- `WebGpuBackend` holds a `u8` tensor four bytes to a word. The product runs
  one workgroup per output column and eight input rows, each lane unpacking
  every 256th byte of the column. The gather runs one invocation per output
  element. In a half graph each rounds a weight to the half, as the
  decomposition stores it, and its result once.
- `PjrtBackend` compiles the decomposition, which XLA fuses.

Each row is the largest deviation of the first token's logits from
onnxruntime's, for Gemma 3 (270M)'s `q4` export, on an NVIDIA RTX 4060 Ti over
Vulkan and on XLA's CPU plugin. Every row picks onnxruntime's tokens.

| Run, in `example/gemma3-270m/`         | "Hello, my name is" | The France prompt |
| -------------------------------------- | ------------------- | ----------------- |
| `wado run --collector drc q4_cpu.wado` | 0.0000873           | 0.0000968         |
| `wado run-webgpu q4_webgpu.wado`       | 0.0000758           | 0.000104          |
| `wado run-pjrt -O2 q4_pjrt.wado`       | 0.0000820           | 0.000102          |

The `q4f16` export computes in halves, so its logits sit as far from
onnxruntime's as the fp16 export's. Every row picks onnxruntime's tokens.

| Run, in `example/gemma3-270m/`            | "Hello, my name is" | The France prompt |
| ----------------------------------------- | ------------------- | ----------------- |
| `wado run --collector drc q4f16_cpu.wado` | 0.156               | 0.102             |
| `wado run-webgpu q4f16_webgpu.wado`       | 0.141               | 0.102             |
| `wado run-pjrt -O2 q4f16_pjrt.wado`       | 0.141               | 0.0703            |

onnxruntime's greedy pick leads the next logit by as little as this, over every
step of every prompt:

| Run, `mise run loam-oracle-generate gemma3-270m` | Smallest lead |
| ------------------------------------------------ | ------------- |
| `generate_q4.json`                               | 0.290         |
| `generate_q4f16.json`                            | 0.141         |

### Mixture of Experts

onnxruntime's `QMoE` runs each token through the `k` experts its row of router
logits ranks highest. Each pick weighs its expert's output by its softmax over
every expert, divided by the picks' sum where `normalize_routing_weights` is
set. onnxruntime divides whether or not it is set, and Loam follows the
definition. An expert is a SwiGLU between two `quantized_product`s, so
`WebGpuBackend` runs both products in its kernels.

`mixture_of_experts` in `runtime/experts.wado` takes one of two forms by the
extents, computing in f32 and rounding once to the graph's element type. With
fewer picks than experts, as in a decode step, it runs each pick on its token's
row. With more, as over a prompt, it runs each expert over every row, weighted
by a gate that is zero where the token did not pick it. Either form is a
`repeated` loop that gathers one expert's slices of the weights at a time, so
its temporaries hold one expert, never all of them.

What `PjrtBackend::analyzing("v5e:1x1")` reports for the two forms, over the
four experts of `graph_cases.wado`'s `experts_case`, through
`tests/conformance/pjrt_topology.wado` under `mise run test-pjrt`:

| Form, over                   | Temporary bytes |
| ---------------------------- | --------------- |
| Each pick, a step of 1 token | 409,600         |
| Each expert, a prompt of 3   | 262,144         |

### Experts Held on Demand

A model's experts may not fit the device: gpt-oss-20b's take most of its
weights. `Model::load` takes a `Budget` for them: bytes, or what the device
holds past the other weights but for a reserve the passes take. WebGPU tells
no free memory, so `WebGpuBackend` finds it by making buffers until the device
reports itself out of memory, once the other weights are kept. Where every expert
fits, they are weights like any other, and nothing below happens. Otherwise the
device holds as many as fit, and each pass loads the ones the tokens route to
that it does not hold.

#### The host reads back the routing

Which experts a layer needs is known only once its router has run. The pass
records a host step there: `Graph::fetched` names the values the host reads and
the ones it gives back. `Programs::run` splits a recording at each host step
into programs of its own. It runs a program, reads the values the step names,
runs the step, and passes what the step gives to the programs after it. A loop
or branch that holds a host step runs on the host instead. The host reads its
count or predicate back, and runs each iteration or the branch it takes as
programs split the same way. A loop or branch without a host step stays inside
a program, so a device still runs it whole.

So a pass waits for the host once a layer, which
[WEP: Loam § The MVP Is Tier 1 Only](../../docs/wep-2026-09-20-loam.md#the-mvp-is-tier-1-only)
says a `QMoE` spares it. That holds only where every expert fits, which a TPU
chip does for gpt-oss-20b
([what it reports](./devices.md#gpt-oss-20b-compiled-for-a-tpu)) and a GPU of
8 GB does not ([the devices' run](./devices.md#gpt-oss-20b-on-the-devices)).

#### The pool

An expert is one slice along the first axis of each `QMoE` input indexed by
expert. A pool is one weight for each of those inputs, whose first axis is its
slots, so a slot holds one expert in each. A layer whose pool has a slot for
each of its experts holds its own, expert `e` in slot `e`, and its pass takes
no host step. A larger pool is shared by a run of layers whose experts are laid
out alike, and holds what their host steps put in it. It holds more than one
layer's experts, since one prompt may route to all of them, and fewer than all
of its layers'.

The host step of a layer reads its picks back, and loads each picked expert the
pool does not hold into a slot the eviction order gives up, among those the
layer does not need. Each backend writes a slot in place, as it laid the weight
out. It gives the layer each expert's slot. Where the layer runs each expert
rather than each pick, it also gives the distinct experts picked, and the layer
runs those alone.

Where workers compute the experts the pool lacks and every slot holds one, a
step of one token writes nothing. It then answers each expert's slot without
reading its picks. The products look their slots up on the device, and the
backend reads the picks once it has queued them. `HeldExperts::settled` counts
them from there.

#### The plan at load

`HeldExperts` plans the pools when the model loads, so the device and the budget
decide them, not the build. It counts the budget at the widths the checkpoint
stores. Where the budget holds every expert of a layout, each layer holds its
own. Otherwise each layout first gets one layer's experts and one more slot, and
the rest of the budget is shared in proportion to the bytes each layout still
lacks. A budget below that is a `LoadError`. A layout's layers then split into
as few runs as keep each pool within what the backend holds in one tensor,
`Backend::pool_slots`: bytes within `i32`, or on WebGPU one binding. A run of one
layer holds its own experts.

#### The eviction order

A pass takes the layers in order, and the next pass takes them again. So when
layer `l` runs, the layer whose experts are needed last is `l` itself, then
`l - 1`. A shared pool gives up a slot of the layer that runs last from here,
`Eviction::LayerOrder`, and among those the one used longest ago. The slot used
longest ago alone, `Recent`, is the worst order for a cycle: it gives up the
experts of the layer that runs next.

`HeldExperts` counts the experts the steps picked and how many a pool held.
After `record_fetches`, it also records each host step's fetch, with the shapes
it planned the pools by. A replay counts each pick of a layer its budget gives
its own experts as held, so every budget is measured over the same picks. The routing reads nothing the pools hold, so
`replayed` reruns one record under any order and budget. `Farthest` knows when
each expert is picked next, so no order holds more than it does.

The share of the experts gpt-oss-20b's steps of one token picked that a pool
held already, replayed under each order from the fetches of the two prompts
`generate.json` records: 701 experts picked over the prompts, then 4,992 over
52 steps. The run recorded them on `PjrtBackend` with a budget of 3 GB, and
replaying that budget under `LayerOrder` gives the counts it reported:

    wado run-pjrt package-loam/example/gpt-oss-20b/pjrt.wado -- 3000000000 64
    wado run package-loam/tools/expert_eviction.wado -- package-loam/example/gpt-oss-20b/build/fetches.json 500000000 1000000000 2000000000 3000000000 4000000000 6000000000 8000000000

| Budget, GB | `Recent` | `Frequent` | `LayerOrder` | `Farthest` |
| ---------- | -------- | ---------- | ------------ | ---------- |
| 0.5        | 0.0%     | 13.4%      | 14.1%        | 31.5%      |
| 1          | 0.0%     | 25.7%      | 27.9%        | 54.2%      |
| 2          | 46.1%    | 44.3%      | 47.0%        | 72.6%      |
| 3          | 62.8%    | 58.5%      | 61.9%        | 82.2%      |
| 4          | 72.7%    | 69.6%      | 73.0%        | 87.7%      |
| 6          | 85.4%    | 85.1%      | 85.8%        | 92.5%      |
| 8          | 91.4%    | 91.7%      | 91.9%        | 93.4%      |

`LayerOrder` holds the most at every budget but 3 GB, where it is within a
point of `Recent`. Below 2 GB `Recent` holds nothing at all, the cycle's worst
case. What separates every order from `Farthest` is which experts a layer will
pick, which only the router knows; that is what loading experts ahead would
close.

#### What the generator pools

A `QMoE` is pooled where each expert weight it reads is an initializer that no
other operand, branch or output reads, stored where the graph's other weights
are. `Params` then holds each of those weights as a pool, its first axis the
slots of its layout. `Model::load` and `Model::embedded` take the budget;
`Params::load` and `Params::embedded` give each layer its own experts.

A program after a host step must not read a weight the step has since written.
So `split` computes a value that reads only weights again in each program that
reads it, rather than passing it across the step.

The operator case `QMoeLayers` runs two layers that share pools holding 6 of
their 8 experts, on every backend. Over two layers onnxruntime sits up
to 4e-4 from the value computed in f64, so the case holds Loam to that value.
`held_experts.wado` holds each device's run of it to the same device's run with
every expert held.
