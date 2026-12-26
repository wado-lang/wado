//! The onnxruntime oracles Loam is checked against. Loam runs onnxruntime as
//! a black box and never reads its code.

pub mod edit;
pub mod generated;
pub mod greedy;
pub mod model;

#[derive(serde::Serialize)]
pub struct Tokenized {
    pub text: String,
    pub ids: Vec<u32>,
}

/// What a `tokenize.json` holds.
#[derive(serde::Serialize)]
pub struct Tokenize {
    pub tokenize: Vec<Tokenized>,
}

/// The ids the tokenizer at `path` gives each of `texts`, its special tokens
/// added where `specials`.
///
/// # Panics
///
/// Where the tokenizer cannot be read or cannot encode a text.
#[must_use]
pub fn tokenized(path: &std::path::Path, specials: bool, texts: &[&str]) -> Tokenize {
    let tokenizer = tokenizers::Tokenizer::from_file(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let tokenize = texts
        .iter()
        .map(|text| Tokenized {
            text: (*text).to_string(),
            ids: tokenizer
                .encode(*text, specials)
                .expect("the tokenizer must encode the text")
                .get_ids()
                .to_vec(),
        })
        .collect();
    Tokenize { tokenize }
}

/// `value` as `JSON.stringify(value, null, 2)` writes it, and a newline, which
/// the expectations written before the oracles moved here hold.
///
/// # Panics
///
/// Where `path` cannot be written.
pub fn write_json(path: &std::path::Path, value: &impl serde::Serialize) {
    let mut json = serde_json::to_string_pretty(value).expect("the value must serialize");
    json.push('\n');
    std::fs::write(path, json).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
}

/// The onnxruntime environment every oracle's sessions run in.
///
/// # Panics
///
/// Where onnxruntime cannot start.
#[must_use]
pub fn onnxruntime() -> ort::environment::Environment {
    ort::init().build().expect("onnxruntime must start")
}

/// A session on one thread. How onnxruntime splits a sum among its threads
/// moves the last bits of the result, so an expectation the oracle writes
/// holds only where the thread count is fixed.
///
/// # Panics
///
/// Where onnxruntime cannot build the session.
#[must_use]
pub fn single_threaded(
    environment: &ort::environment::Environment,
) -> ort::session::builder::SessionBuilder {
    ort::session::Session::builder(environment)
        .and_then(|b| Ok(b.with_intra_threads(1)?))
        .expect("onnxruntime must build a session on one thread")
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
    if (1e-6..1e21).contains(&x.abs()) {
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
