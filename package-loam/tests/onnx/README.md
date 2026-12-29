# ONNX backend test data

One larger model and its output from [onnx/onnx](https://github.com/onnx/onnx),
licensed under the Apache License 2.0. Copied from
`onnx/backend/test/data/` at commit `718bf2eaa65ad7df49f1fb2dfc91e15f51a1ef92`,
keeping the upstream directory layout, so a path here names the path there.

The protobuf reader's tests read them.
[`../conformance/onnx/`](../conformance/onnx/README.md) holds the models Loam
compiles, and says how `mise run sync-onnx-data` fetches both.
