//! An example's model on onnxruntime's WebGPU provider: the program
//! generate.wado times, timed as harness.hpp times the C++ arms. Each step
//! reads back only the next token, which the graph picks
//! ([`loam_oracle::edit::picking`]), and keeps the cache on the device.
//!
//!     onnxruntime_webgpu <benchmark> <example> [export] [prompt] [steps]
//!
//! `<benchmark>` names the table the record goes to, which only the caller
//! knows: one example's exports may share a table or each have one.

use std::time::Instant;

use loam_oracle::edit::{NEXT, Pick, picking};
use loam_oracle::greedy::{Provider, STEPS, Sessions, decoder, recorded_ids, step};
use loam_oracle::onnxruntime;

const PROMPT: &str = "Hello, my name is";
const WARMUP: usize = 1;
const ITERATIONS: usize = 3;

fn main() {
    const USAGE: &str = "usage: onnxruntime_webgpu <benchmark> <example> [export] [prompt] [steps]";
    let mut args = std::env::args().skip(1);
    let benchmark = args.next().expect(USAGE);
    let name = args.next().expect(USAGE);
    let export = args.next();
    let prompt = args.next();
    let steps = args
        .next()
        .map_or(STEPS, |n| n.parse().expect("the steps are a count"));
    let d = decoder(&name, export.as_deref());
    let ids = recorded_ids(&name, prompt.as_deref().unwrap_or(PROMPT));
    let environment = onnxruntime();
    let mut sessions = Sessions::open(
        &environment,
        &d,
        &picking(&d.model, d.vocab, Pick::Blocks),
        Provider::WebGpu,
    );
    let mut continued = || {
        let mut generated = Vec::with_capacity(steps);
        let mut caches = Vec::new();
        let mut fresh = ids.clone();
        let mut seen = 0;
        let mut each = Vec::with_capacity(steps);
        while generated.len() < steps {
            let started = Instant::now();
            let out = step(
                &mut sessions,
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
            each.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        let mut after = each.split_off(1);
        #[allow(clippy::cast_precision_loss)]
        let mean = after.iter().sum::<f64>() / after.len() as f64;
        after.sort_by(f64::total_cmp);
        let at = |of: usize| after[after.len() * of / 100];
        eprintln!(
            "a token after the first: mean {mean:.2} ms, median {:.2}, 95% {:.2}, longest {:.2}",
            at(50),
            at(95),
            after[after.len() - 1],
        );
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
    let elapsed_ns = started.elapsed().as_nanos();
    println!(
        "{{\"benchmark\":\"{benchmark}\",\"phase\":\"generate\",\"iterations\":{ITERATIONS},\
         \"elapsed_ns\":{elapsed_ns},\"work_per_iter\":{steps},\"unit\":\"tokens\"}}"
    );
    let words: Vec<String> = generated.iter().map(ToString::to_string).collect();
    println!("generated = [{}]", words.join(", "));
}
