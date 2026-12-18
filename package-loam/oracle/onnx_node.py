"""Writes ONNX's backend node tests, each answered by onnxruntime.

ONNX builds its node tests in memory as its `BackendTest` discovers them, and
hands each to a backend through the interface ONNX documents: `prepare` the
model, then `run` it on the inputs. This backend is onnxruntime on one thread,
and it writes what it is handed and what onnxruntime answers, laid out as ONNX
laid the cases out on disk:

    <out>/node/<case>/model.onnx
    <out>/node/<case>/test_data_set_0/input_<i>.pb
    <out>/node/<case>/test_data_set_0/output_<i>.pb

`BackendTest` then holds onnxruntime's answer to ONNX's expected output, and
<out>/node.txt says for each case whether the two agree:

    <case> agrees
    <case> differs <ONNX's message>
    <case> refused <onnxruntime's message>

and <out>/differences.txt holds ONNX's whole message for each that differs.

A case whose inputs or outputs are not all tensors is written with no test
data, and node.txt says so.

    mise run loam-onnx-node
"""

from __future__ import annotations

import ctypes
import os
import sys
import unittest

import numpy
import onnx
import onnx.backend.test
import onnxruntime
from onnx import numpy_helper
from onnx.backend.base import Backend, BackendRep

OUT = sys.argv[1]


def written(directory: str, inputs: list[object], outputs: list[object]) -> bool:
    """Writes each input as `input_<i>.pb` and each output as `output_<i>.pb`,
    or nothing where one of them is not a tensor."""
    if not all(isinstance(v, numpy.ndarray) for v in inputs + outputs):
        return False
    for kind, values in (("input", inputs), ("output", outputs)):
        for i, v in enumerate(values):
            tensor = numpy_helper.from_array(v)
            with open(os.path.join(directory, f"{kind}_{i}.pb"), "wb") as f:
                f.write(tensor.SerializeToString())
    return True


class OrtRep(BackendRep):
    def __init__(self, model: onnx.ModelProto) -> None:
        self.model = model
        self.case = model.graph.name
        self.dir = os.path.join(OUT, "node", self.case)
        os.makedirs(self.dir, exist_ok=True)
        with open(os.path.join(self.dir, "model.onnx"), "wb") as f:
            f.write(model.SerializeToString())
        options = onnxruntime.SessionOptions()
        options.intra_op_num_threads = 1
        options.inter_op_num_threads = 1
        self.session = onnxruntime.InferenceSession(
            model.SerializeToString(), options, providers=["CPUExecutionProvider"]
        )

    def run(self, inputs: list[object], **kwargs: object) -> list[object]:
        # A rank-0 input may come as a numpy scalar, which onnxruntime takes
        # only as an array.
        inputs = [numpy.asarray(v) if isinstance(v, numpy.generic) else v for v in inputs]
        names = [i.name for i in self.session.get_inputs()]
        foreign = any(isinstance(v, numpy.ndarray) and not native(v.dtype) for v in inputs) or any(
            not native(onnx.helper.tensor_dtype_to_np_dtype(t)) for t in self.output_types() if t != 0
        )
        if foreign:
            outputs = self.run_as_ort_values(names, inputs)
        else:
            outputs = self.declared(self.session.run(None, dict(zip(names, inputs))))
        data = os.path.join(self.dir, "test_data_set_0")
        os.makedirs(data, exist_ok=True)
        if not written(data, list(inputs), list(outputs)):
            NOT_TENSORS.add(self.case)
        return outputs

    def output_types(self) -> list[int]:
        return [o.type.tensor_type.elem_type for o in self.model.graph.output]

    def run_as_ort_values(self, names: list[str], inputs: list[object]) -> list[object]:
        """Runs where an input or an output is of an element type numpy lacks,
        such as an f8 or bf16, which onnxruntime takes and gives only as an
        `OrtValue` of the type the model declares."""
        declared = {i.name: i.type.tensor_type.elem_type for i in self.model.graph.input}
        feeds = {}
        for name, v in zip(names, inputs):
            if native(v.dtype):
                feeds[name] = onnxruntime.OrtValue.ortvalue_from_numpy(v)
                continue
            value = onnxruntime.OrtValue.ortvalue_from_shape_and_type(list(v.shape), declared[name])
            data = packed(v, declared[name])
            ctypes.memmove(value.data_ptr(), data, len(data))
            feeds[name] = value
        outputs = self.session.run_with_ort_values(None, feeds)
        return self.declared([value_of(out, t) for out, t in zip(outputs, self.output_types())])

    def declared(self, outputs: list[object]) -> list[object]:
        """`outputs` in the element types the model declares: onnxruntime gives
        an f8 output as the bytes of a `uint8` array."""
        result = []
        for value, element in zip(outputs, self.output_types()):
            if isinstance(value, numpy.ndarray) and element != 0:
                dtype = onnx.helper.tensor_dtype_to_np_dtype(element)
                if value.dtype != dtype and value.dtype.itemsize == dtype.itemsize:
                    value = value.view(dtype)
            result.append(value)
        return result


def value_of(out: onnxruntime.OrtValue, element: int) -> object:
    """`out` as numpy holds it; one numpy lacks the type of, read from its
    bytes."""
    if element == 0:
        return out.numpy()
    dtype = onnx.helper.tensor_dtype_to_np_dtype(element)
    if native(dtype):
        return out.numpy()
    shape = out.shape()
    count = int(numpy.prod(shape))
    bits = BITS.get(element)
    if bits is None:
        data = ctypes.string_at(out.data_ptr(), count * dtype.itemsize)
        return numpy.frombuffer(data, dtype=dtype).reshape(shape).copy()
    per_byte = 8 // bits
    data = numpy.frombuffer(ctypes.string_at(out.data_ptr(), -(-count // per_byte)), numpy.uint8)
    codes = numpy.stack([(data >> (bits * i)) & ((1 << bits) - 1) for i in range(per_byte)], -1)
    codes = codes.reshape(-1)[:count].astype(numpy.uint8)
    if element in SIGNED:
        # numpy holds a signed sub-byte integer sign-extended to its byte.
        codes = numpy.where(codes >> (bits - 1), codes | (0xFF << bits) & 0xFF, codes).astype(numpy.uint8)
    return codes.view(dtype).reshape(shape)


# The element types narrower than a byte, by their width in bits. numpy holds
# one such element to a byte, and onnxruntime packs them, the first element in
# the lowest bits.
BITS = {
    onnx.TensorProto.INT4: 4,
    onnx.TensorProto.UINT4: 4,
    onnx.TensorProto.FLOAT4E2M1: 4,
    onnx.TensorProto.INT2: 2,
    onnx.TensorProto.UINT2: 2,
}
SIGNED = {onnx.TensorProto.INT4, onnx.TensorProto.INT2}


def packed(v: numpy.ndarray, element: int) -> bytes:
    """The bytes onnxruntime holds `v` in, as an `element` tensor."""
    bits = BITS.get(element)
    if bits is None:
        return numpy.ascontiguousarray(v).tobytes()
    per_byte = 8 // bits
    codes = numpy.ascontiguousarray(v).reshape(-1).view(numpy.uint8) & ((1 << bits) - 1)
    codes = numpy.pad(codes, (0, -len(codes) % per_byte)).reshape(-1, per_byte)
    return sum(codes[:, i].astype(numpy.uint8) << (bits * i) for i in range(per_byte)).astype(numpy.uint8).tobytes()


def native(dtype: numpy.dtype) -> bool:
    """Whether numpy itself defines `dtype`, so onnxruntime takes it as numpy
    holds it. ml_dtypes' f8 and bf16 types are user-defined, which numpy marks
    with 2."""
    return dtype.isbuiltin == 1


class OrtBackend(Backend):
    @classmethod
    def prepare(cls, model: onnx.ModelProto, device: str = "CPU", **kwargs: object) -> OrtRep:
        return OrtRep(model)

    @classmethod
    def supports_device(cls, device: str) -> bool:
        return device == "CPU"


NOT_TENSORS: set[str] = set()


class Recorded(unittest.TestResult):
    """Each case's outcome, by the case's name."""

    def __init__(self) -> None:
        super().__init__()
        self.outcomes: dict[str, str] = {}
        # ONNX's whole message for each case that differs.
        self.differences: dict[str, str] = {}

    @staticmethod
    def case(test: unittest.TestCase) -> str:
        # A test method is named `test_<case>_cpu`.
        return test._testMethodName.removesuffix("_cpu")

    @staticmethod
    def first_line(err: tuple) -> str:
        return str(err[1]).strip().splitlines()[0] if str(err[1]).strip() else err[0].__name__

    def addSuccess(self, test: unittest.TestCase) -> None:
        self.outcomes[self.case(test)] = "agrees"

    def addFailure(self, test: unittest.TestCase, err: tuple) -> None:
        self.outcomes[self.case(test)] = f"differs {self.first_line(err)}"
        self.differences[self.case(test)] = str(err[1])

    def addError(self, test: unittest.TestCase, err: tuple) -> None:
        self.outcomes[self.case(test)] = f"refused {self.first_line(err)}"

    def addSkip(self, test: unittest.TestCase, reason: str) -> None:
        self.outcomes[self.case(test)] = f"skipped {reason}"


def main() -> None:
    backend_test = onnx.backend.test.BackendTest(OrtBackend, __name__)
    # Each case is a test per device; onnxruntime here runs on the CPU.
    loader = unittest.TestLoader()
    loader.testMethodPrefix = "test_"
    cases = backend_test.test_cases["OnnxBackendNodeModelTest"]
    suite = unittest.TestSuite(
        cases(name) for name in loader.getTestCaseNames(cases) if name.endswith("_cpu")
    )
    result = Recorded()
    suite.run(result)
    with open(os.path.join(OUT, "node.txt"), "w") as f:
        for case, outcome in sorted(result.outcomes.items()):
            if case in NOT_TENSORS:
                outcome = f"{outcome} (not all tensors; no test data written)"
            f.write(f"{case} {outcome}\n")
    with open(os.path.join(OUT, "differences.txt"), "w") as f:
        for case, message in sorted(result.differences.items()):
            f.write(f"== {case}\n{message}\n\n")
    counts: dict[str, int] = {}
    for outcome in result.outcomes.values():
        kind = outcome.split()[0]
        counts[kind] = counts.get(kind, 0) + 1
    print(", ".join(f"{n} {k}" for k, n in sorted(counts.items())))


if __name__ == "__main__":
    main()
