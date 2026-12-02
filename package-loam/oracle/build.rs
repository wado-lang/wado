// The ONNX schema Loam reads models by, compiled without `protoc`.
fn main() {
    let schema = "../src/onnx.proto";
    println!("cargo:rerun-if-changed={schema}");
    let descriptors = protox::compile([schema], ["../src"]).expect("onnx.proto must compile");
    prost_build::compile_fds(descriptors).expect("prost must generate the ONNX types");
}
