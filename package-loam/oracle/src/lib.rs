//! The onnxruntime oracles Loam is checked against. Loam runs onnxruntime as
//! a black box and never reads its code.

pub mod model;

/// The onnxruntime environment every oracle's sessions run in.
///
/// # Panics
///
/// Where onnxruntime cannot start.
#[must_use]
pub fn onnxruntime() -> ort::environment::Environment {
    ort::init().build().expect("onnxruntime must start")
}

/// `x` as JavaScript's `Number.prototype.toString` spells it, which the
/// expectations written before the oracles moved here use.
#[must_use]
pub fn js_number(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if x == 0.0 {
        return "0".to_string();
    }
    if 1e-6 <= x.abs() && x.abs() < 1e21 {
        return format!("{x}");
    }
    let spelled = format!("{x:e}");
    match spelled.split_once('e') {
        Some((mantissa, exponent)) if !exponent.starts_with('-') => {
            format!("{mantissa}e+{exponent}")
        }
        _ => spelled,
    }
}

// prost's output, whose doc comments are onnx.proto's.
#[allow(clippy::all, clippy::pedantic)]
pub mod onnx {
    include!(concat!(env!("OUT_DIR"), "/onnx.rs"));
}
