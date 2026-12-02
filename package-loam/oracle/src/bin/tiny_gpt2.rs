//! Writes tiny-gpt2's expectations, each from onnxruntime, as the README beside
//! each model says:
//!
//! - `test_data_set_<n>/` beside `model.onnx`, one per sequence: the inputs and
//!   the logits, each a bare `TensorProto`. The sequences differ in length, so one
//!   module compiled with the length left symbolic must reproduce both.
//! - `merged/test_data_set_<n>/`: the prompt through the branch without a past,
//!   then each decoding step through the branch with one, against the keys and
//!   values the run before it returned.
//! - `with-past/test_data_set_<n>/`: one per decoding step, the prompt run
//!   through `model.onnx` and each step through `with-past/model.onnx`.
//! - `generate.json`: the ids the tokenizer gives each of a set of texts, and
//!   the tokens onnxruntime picks greedily after each prompt.
//!
//!   mise run loam-oracle-tiny-gpt2

use std::path::{Path, PathBuf};

use loam_oracle::greedy::{Provider, opened, pick};
use loam_oracle::model::{FLOAT, INT64, tensor_proto};
use loam_oracle::{Tokenized, onnxruntime, tokenized, write_json};
use ort::environment::Environment;
use ort::session::Session;
use ort::value::{DynValue, Tensor};
use prost::Message;
use serde::Serialize;

const PROMPT: [i64; 4] = [1, 5, 42, 7];
const STEPS: [i64; 2] = [11, 13];

fn here() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/models/tiny-gpt2")
}

fn session(environment: &Environment, model: &Path) -> Session {
    opened(environment, model, Provider::Cpu)
}

fn int64(values: &[i64]) -> DynValue {
    loam_oracle::greedy::int64(values.to_vec())
}

fn ones(n: usize) -> DynValue {
    int64(&vec![1; n])
}

/// `value`, an int64 or float tensor, as the bare `TensorProto` `name`.
fn proto(name: &str, value: &DynValue) -> Vec<u8> {
    let (ty, dims, raw) = if let Ok((shape, data)) = value.try_extract_tensor::<i64>() {
        (
            INT64,
            shape.to_vec(),
            data.iter().flat_map(|v| v.to_le_bytes()).collect(),
        )
    } else {
        let (shape, data) = value
            .try_extract_tensor::<f32>()
            .expect("an int64 or float tensor");
        (
            FLOAT,
            shape.to_vec(),
            data.iter().flat_map(|v| v.to_le_bytes()).collect(),
        )
    };
    tensor_proto(name, ty, &dims, raw).encode_to_vec()
}

/// Writes `test_data_set_<n>/` under `dir`: each of `files`, a name and a tensor.
fn write_set(dir: &Path, n: usize, files: &[(&str, &str, &DynValue)]) {
    let set = dir.join(format!("test_data_set_{n}"));
    std::fs::create_dir_all(&set).expect("the model's directory must be writable");
    for (file, name, value) in files {
        std::fs::write(set.join(file), proto(name, value)).expect("the test data must be writable");
    }
}

fn logits_of(outputs: &mut ort::session::SessionOutputs) -> DynValue {
    outputs
        .remove("logits")
        .expect("the model must return its logits")
}

fn oracle(environment: &Environment) {
    let mut model = session(environment, &here().join("model.onnx"));
    for (n, ids) in [&[1, 5, 42, 7][..], &[3, 14, 15, 92, 65, 35, 89]]
        .iter()
        .enumerate()
    {
        let (input_ids, mask) = (int64(ids), ones(ids.len()));
        let logits = logits_of(
            &mut model
                .run(vec![
                    ("input_ids", input_ids.view()),
                    ("attention_mask", mask.view()),
                ])
                .expect("the model must run"),
        );
        write_set(
            &here(),
            n,
            &[
                ("input_0.pb", "input_ids", &input_ids),
                ("input_1.pb", "attention_mask", &mask),
                ("output_0.pb", "logits", &logits),
            ],
        );
    }
}

/// Each cache input of `session`, `past_key_values.…`, by the output that
/// returns it, `present.…`.
fn caches(session: &Session) -> Vec<(String, String)> {
    session
        .inputs()
        .iter()
        .filter_map(|i| {
            i.name()
                .strip_prefix("past_key_values.")
                .map(|rest| (i.name().to_string(), format!("present.{rest}")))
        })
        .collect()
}

fn merged(environment: &Environment) {
    let dir = here().join("merged");
    let mut model = session(environment, &dir.join("model.onnx"));
    let names = caches(&model);
    let empty: DynValue = Tensor::from_array((vec![1i64, 4, 0, 8], Vec::<f32>::new()))
        .expect("an empty cache")
        .into();
    let mut past: Option<Vec<DynValue>> = None;
    let mut length = 0;
    let fed: Vec<Vec<i64>> = std::iter::once(PROMPT.to_vec())
        .chain(STEPS.iter().map(|t| vec![*t]))
        .collect();
    for (n, tokens) in fed.iter().enumerate() {
        length += tokens.len();
        let input_ids = int64(tokens);
        let mask = ones(length);
        let branch: DynValue = Tensor::from_array((vec![1i64], vec![past.is_some()]))
            .expect("a bool")
            .into();
        let mut feeds = vec![
            ("input_ids".to_string(), input_ids.view()),
            ("attention_mask".to_string(), mask.view()),
            ("use_cache_branch".to_string(), branch.view()),
        ];
        for (i, (input, _)) in names.iter().enumerate() {
            feeds.push((
                input.clone(),
                past.as_ref().map_or(&empty, |p| &p[i]).view(),
            ));
        }
        let mut out = model.run(feeds).expect("the model must run");
        let logits = logits_of(&mut out);
        past = Some(
            names
                .iter()
                .map(|(_, present)| {
                    out.remove(present)
                        .expect("the model must return its cache")
                })
                .collect(),
        );
        drop(out);
        write_set(
            &dir,
            n,
            &[
                ("input_0.pb", "input_ids", &input_ids),
                ("output_0.pb", "logits", &logits),
            ],
        );
    }
}

fn with_past(environment: &Environment) {
    let dir = here().join("with-past");
    let mut decoder = session(environment, &here().join("model.onnx"));
    let mut step = session(environment, &dir.join("model.onnx"));
    let names = caches(&step);
    let (input_ids, mask) = (int64(&PROMPT), ones(PROMPT.len()));
    let mut out = decoder
        .run(vec![
            ("input_ids", input_ids.view()),
            ("attention_mask", mask.view()),
        ])
        .expect("the decoder must run");
    let mut past: Vec<DynValue> = names
        .iter()
        .map(|(_, present)| {
            out.remove(present)
                .expect("the decoder must return its cache")
        })
        .collect();
    drop(out);
    let mut length = PROMPT.len();
    for (n, token) in STEPS.iter().enumerate() {
        length += 1;
        let input_ids = int64(&[*token]);
        let mask = ones(length);
        let mut feeds = vec![
            ("input_ids".to_string(), input_ids.view()),
            ("attention_mask".to_string(), mask.view()),
        ];
        for (i, (input, _)) in names.iter().enumerate() {
            feeds.push((input.clone(), past[i].view()));
        }
        let mut out = step.run(feeds).expect("the step must run");
        let logits = logits_of(&mut out);
        past = names
            .iter()
            .map(|(_, present)| out.remove(present).expect("the step must return its cache"))
            .collect();
        drop(out);
        write_set(
            &dir,
            n,
            &[
                ("input_0.pb", "input_ids", &input_ids),
                ("output_0.pb", "logits", &logits),
            ],
        );
    }
}

#[derive(Serialize)]
struct Continued {
    prompt: String,
    ids: Vec<u32>,
    generated: Vec<u32>,
    text: String,
}

#[derive(Serialize)]
struct GenerateJson {
    tokenize: Vec<Tokenized>,
    generate: Vec<Continued>,
}

fn generate(environment: &Environment) {
    const TEXTS: [&str; 13] = [
        "Hello world",
        "It's what they've said: we'll see, I'd guess, you're right, I'm here.",
        "Don't SHOUT'S",
        "  two leading spaces, and three   inside",
        "trailing spaces   ",
        "tab\there\nnewline\n\nblank line",
        " \n mixed \t\n whitespace",
        "digits 12345 and 3.14 and x2",
        "punctuation!!! ...?? (braces) [brackets] {curly} <angle> #hash @at",
        "café naïve Ωmega",
        "日本語のテキスト",
        "emoji 😀👍🏽 done",
        "end<|endoftext|>start",
    ];
    const PROMPTS: [&str; 2] = ["Hello, my name is", "The quick brown fox"];
    const GENERATED: usize = 8;
    let path = here().join("tokenizer.json");
    let tokenizer = tokenizers::Tokenizer::from_file(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    // Byte-level decoding is exact.
    let decode = |ids: &[u32]| {
        tokenizer
            .decode(ids, false)
            .expect("the tokenizer must decode")
    };
    let tokenize = tokenized(&path, false, &TEXTS).tokenize;
    for t in &tokenize {
        assert_eq!(decode(&t.ids), t.text, "no round trip");
    }
    let mut model = session(environment, &here().join("model.onnx"));
    let mut lead = f32::INFINITY;
    let mut generate = Vec::new();
    for prompt in PROMPTS {
        let ids = tokenized(&path, false, &[prompt]).tokenize.remove(0).ids;
        let mut all = ids.clone();
        for _ in 0..GENERATED {
            let fed: Vec<i64> = all.iter().map(|id| i64::from(*id)).collect();
            let (input_ids, mask) = (int64(&fed), ones(fed.len()));
            let mut out = model
                .run(vec![
                    ("input_ids", input_ids.view()),
                    ("attention_mask", mask.view()),
                ])
                .expect("the model must run");
            let logits = logits_of(&mut out);
            let (shape, data) = logits.try_extract_tensor::<f32>().expect("float logits");
            let vocab = usize::try_from(shape[2]).expect("a vocabulary has a size");
            let last = &data[data.len() - vocab..];
            let (best, margin) = pick(last);
            lead = lead.min(margin);
            all.push(u32::try_from(best).expect("a token fits a u32"));
        }
        generate.push(Continued {
            prompt: prompt.to_string(),
            generated: all[ids.len()..].to_vec(),
            text: decode(&all),
            ids,
        });
    }
    write_json(
        &here().join("generate.json"),
        &GenerateJson { tokenize, generate },
    );
    println!("smallest lead of a greedy pick over the runner-up: {lead}");
}

fn main() {
    let environment = onnxruntime();
    oracle(&environment);
    merged(&environment);
    with_past(&environment);
    generate(&environment);
}
