# Loam's Core IR

This is the design for how Loam reaches every operator onnxruntime runs. Each
ONNX operator becomes a few operations of a small core set as the model is
read. Every analysis after that reads the core operations only. The first item
of [TODO.md](../TODO.md)'s roadmap carries it out.

## Context

ONNX's default domain defines about 200 operators. onnxruntime defines a few
hundred more of its own, and `ai.onnx.ml` adds more again. Loam lowers about 50
of them.

Each analysis Loam runs reads the ONNX operator by its name: the list of
operators lowered in `graph.wado`, stage 0's shape rules in `infer.wado`, the build-time
evaluation in `fold.wado`, the rows of `rows.wado`, the padding of `pad.wado`,
the lowering in `lowering.wado`, and the emission in `emit_ops.wado`. One
operator is named in up to seven of them, and each analysis has a default of
its own for an operator it does not name. So an operator added to some
analyses and not to another passes unseen and computes the wrong thing. That
is how an attribute could be dropped without notice until the reader checked
each node against the specification's form of its operator.

Adding operators this way multiplies the work and the risk alike: each new
operator means a decision in every analysis.

A few operators already take a shorter path. `Gelu`,
`SimplifiedLayerNormalization` and `Clip`, among others, become their function
bodies, as ONNX defines them, so no analysis after stage 0 sees them at all.

## Decision

### Two layers

- An ONNX operator is a decomposition. Stage 0 replaces each node by the core
  operations that compute it, at the opset version the model imports, once it
  knows the element of each operand. Writing that decomposition is all that
  adding an operator takes.
- A core operation is one of a small set, a subset of StableHLO's operations.
  The `Graph` trait in `src/runtime/hlo.wado` is nearly that set already. Stage
  0, folding, rows, padding, lowering and emission read core operations only,
  each matching every one of them with no default arm. A core operation added
  stops the build of Loam itself until every analysis has decided what it does.

The core set grows only where an operator cannot be written in it: a `sort`
for `TopK`, an `fft` for `DFT`, and so on. Each such operation is implemented
by every backend, as the roadmap requires of every item.

### Composites

An operation whose speed needs a kernel of its own is a composite, as
StableHLO's `composite` is: a core operation that carries its decomposition
with it. `GroupQueryAttention`, `QMoE`, `MatMulNBits`, `GatherBlockQuantized`
and the attention Loam finds in GPT-2's graph are composites. A backend with a
kernel for one runs the kernel. One without it runs the decomposition. The
decomposition is the reference the kernel is held to, so `Cpu` stays the
reference for every backend.

A composite is added where a benchmark shows the decomposition is slow, never
before.

### Schemas from the specification

The facts about an operator that the specification states are generated, not
written by hand. These are its attributes and their defaults, its operands and
outputs, its type constraints, and the opset version each form is available
from. The generator reads ONNX's `docs/Changelog.md` and onnxruntime's
`docs/ContribOperators.md`, both of which `AGENTS.md` lets Loam read. A
decomposition is then checked against the schema of the version it is written
for: a node with an attribute the schema does not name stops the read, and an
attribute the decomposition does not read is an error in the decomposition.

### Where a failure is reported

A core operation keeps the ONNX node it came from. Every refusal names that
node and its operator, as now, never the core operation alone.

## What this changes

- An operator's attributes, operands and outputs are generated into
  `src/schema_forms.wado` rather than written, and so, later, are its type
  constraints.
- `function_body` becomes the one way an ONNX operator enters Loam.
- Stage 0's shape rules, folding, rows and padding are written for core
  operations, and StableHLO's specification states each one's shape. The rules
  for ONNX operators go away as each operator moves to a decomposition.
- The attention Loam recognizes across GPT-2's nodes is recognized as a
  composite before the analyses run, rather than by `lowering.wado`.
- The StableHLO front end, under Later in `TODO.md`, reads into the same core
  operations, so a JAX model reaches every analysis without one of its own.

## The steps

1. New operators are added as decompositions into the operators Loam already
   lowers, which serve as the core set for now. No analysis changes.
2. The schemas are generated, without type constraints yet, and the reader
   checks each node of a lowered operator against its form: its attributes and
   its count of operands and outputs. The read refuses a node carrying an
   attribute its decomposition does not read, and `tests/schema_test.wado`
   lists what the lowering of every other operator reads. The nodes a
   decomposition writes are not checked against a form: they take the forms
   Loam lowers, which step 3 replaces with core operations.
3. The operators Loam lowers move one at a time from ONNX operators to core
   operations, until every analysis reads core operations alone. Each analysis
   then matches them with no default arm.
4. `GroupQueryAttention`, `QMoE`, `MatMulNBits`, `GatherBlockQuantized` and
   GPT-2's attention become composites.

## Open questions

- Whether the type-level axes that stage 0 names (Axis Identity Is a Type)
  carry through a decomposition unchanged. Each StableHLO operation states how
  its result's axes relate to its operands', which suggests they do, but step 3
  is where it is shown.
- How a composite is recognized across several ONNX nodes, as GPT-2's attention
  is, rather than from one node, as `GroupQueryAttention` is.
- Whether a decomposition that folds at build time, as `Shape` and `Range` do,
  folds in the core operations or before the decomposition.
