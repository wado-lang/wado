//! The onnxruntime oracles Loam is checked against. Loam runs onnxruntime as
//! a black box and never reads its code.

// prost's output, whose doc comments are onnx.proto's.
#[allow(clippy::all, clippy::pedantic)]
pub mod onnx {
    include!(concat!(env!("OUT_DIR"), "/onnx.rs"));
}
