//! An example's model on onnxruntime's WebGPU provider: the program
//! generate.wado times, timed as harness.hpp times the C++ arms. Each step
//! reads back only the next token, which the graph picks
//! ([`loam_oracle::edit::picking`]), and keeps the cache on the device.
//!
//!     onnxruntime_webgpu <example> [export]

use std::time::Instant;

use loam_oracle::edit::{NEXT, Pick, picking};
use loam_oracle::greedy::{Provider, STEPS, decoder, example, opened, step};
use loam_oracle::onnxruntime;

const PROMPT: &str = "Hello, my name is";
const WARMUP: usize = 1;
const ITERATIONS: usize = 3;

fn main() {
    let mut args = std::env::args().skip(1);
    let name = args
        .next()
        .expect("usage: onnxruntime_webgpu <example> [export]");
    let export = args.next();
    let d = decoder(&name, export.as_deref());
    let recorded: serde_json::Value = serde_json::from_slice(
        &std::fs::read(example(&name).join("generate.json")).expect("generate.json must exist"),
    )
    .expect("generate.json must be JSON");
    let ids: Vec<i64> = recorded["generate"]
        .as_array()
        .and_then(|all| all.iter().find(|g| g["prompt"] == PROMPT))
        .and_then(|g| g["ids"].as_array())
        .expect("generate.json must record the prompt")
        .iter()
        .map(|id| id.as_i64().expect("an id is an integer"))
        .collect();
    let environment = onnxruntime();
    let mut session = opened(
        &environment,
        &picking(&d.model, d.vocab, Pick::Blocks),
        Provider::WebGpu,
    );
    let mut continued = || {
        let mut generated = Vec::with_capacity(STEPS);
        let mut caches = Vec::new();
        let mut fresh = ids.clone();
        let mut seen = 0;
        while generated.len() < STEPS {
            let out = step(
                &mut session,
                &d,
                Provider::WebGpu,
                &fresh,
                seen,
                &mut caches,
                &[NEXT],
            );
            let (_, next) = out[1]
                .try_extract_tensor::<i64>()
                .expect("the pick is an int64");
            seen += fresh.len();
            generated.push(next[0]);
            fresh = vec![next[0]];
        }
        generated
    };
    for _ in 0..WARMUP {
        continued();
    }
    let started = Instant::now();
    let mut generated = Vec::new();
    for _ in 0..ITERATIONS {
        generated = continued();
    }
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    #[allow(clippy::cast_precision_loss)]
    let rate = (STEPS * ITERATIONS) as f64 / (elapsed / 1000.0);
    #[allow(clippy::cast_precision_loss)]
    let per_iteration = elapsed / ITERATIONS as f64;
    println!("generate: {rate:.2} tokens/s   ({per_iteration:.3} ms/iter, {ITERATIONS} iter)");
    let words: Vec<String> = generated.iter().map(ToString::to_string).collect();
    println!("generated = [{}]", words.join(", "));
}
