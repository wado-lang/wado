//! A decoder continued greedily on onnxruntime, as Loam runs one: each step
//! feeds only the new tokens and the attention cache of the rest, and the cache
//! stays where the provider computed it.

use std::path::{Path, PathBuf};
use std::time::Instant;

use half::f16;
use ort::environment::Environment;
use ort::memory::{AllocationDevice, AllocatorType, MemoryInfo, MemoryType};
use ort::session::Session;
use ort::value::{DynValue, Tensor, TensorElementType};
use serde::Serialize;

use crate::edit::exact;
use crate::write_json;

pub const STEPS: usize = 32;

/// How to feed an example's exported decoder.
pub struct Decoder {
    pub model: PathBuf,
    /// The graph that embeds the ids for a decoder that takes no ids: it gives
    /// `inputs_embeds` and `per_layer_inputs`.
    pub embedding: Option<PathBuf>,
    /// The shape of each layer's cache before the first token.
    pub empty_past: Vec<[i64; 4]>,
    /// The logits' last extent.
    pub vocab: i64,
    /// Whether the cache and the logits are float16.
    pub half: bool,
    /// Whether the graph branches on `use_cache_branch`, whether it is given a past.
    pub cache_branch: bool,
}

/// The directory of the example `name`.
///
/// # Panics
///
/// Where `CARGO_MANIFEST_DIR` has no parent.
#[must_use]
pub fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the oracle lies in package-loam")
        .join("example")
        .join(name)
}

/// The decoder of `example` that `export` names, the stem of its model's file;
/// the first the example exports where `export` is `None`.
///
/// # Panics
///
/// Where the example has no decoder, or no export of that name.
#[must_use]
pub fn decoder(name: &str, export: Option<&str>) -> Decoder {
    let dir = example(name);
    let (exports, empty_past, vocab, half_exports, cache_branch): (&[&str], _, _, &[&str], _) =
        match name {
            "gemma3-270m" => (
                &["model", "model_fp16", "model_q4", "model_q4f16"],
                vec![[1, 1, 0, 256]; 18],
                262_144,
                &["model_fp16", "model_q4f16"],
                false,
            ),
            "gemma4-e2b" => (
                &["decoder_model_merged_q2f16"],
                // Every fifth layer attends to the whole text, by wider heads.
                (1..=15)
                    .map(|layer| [1, 1, 0, if layer % 5 == 0 { 512 } else { 256 }])
                    .collect(),
                262_144,
                &["decoder_model_merged_q2f16"],
                false,
            ),
            "gpt-oss-20b" => (
                &["model_q4f16"],
                vec![[1, 8, 0, 64]; 24],
                201_088,
                &["model_q4f16"],
                false,
            ),
            "gpt2-124m" => (
                &["decoder_model_merged"],
                vec![[1, 12, 0, 64]; 12],
                50_257,
                &[],
                true,
            ),
            other => panic!("no decoder for the example {other}"),
        };
    let stem = export.unwrap_or(exports[0]);
    assert!(
        exports.contains(&stem),
        "{name} exports {exports:?}, not {stem}"
    );
    let model = if name == "gpt2-124m" {
        dir.join(format!("{stem}.onnx"))
    } else {
        dir.join("build").join(format!("{stem}.onnx"))
    };
    Decoder {
        model,
        embedding: (name == "gemma4-e2b").then(|| dir.join("build/embed_tokens_q2f16.onnx")),
        empty_past,
        vocab,
        half: half_exports.contains(&stem),
        cache_branch,
    }
}

/// Where onnxruntime runs a decoder.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Cpu,
    WebGpu,
}

fn memory(provider: Provider) -> MemoryInfo<'static> {
    let device = match provider {
        Provider::Cpu => AllocationDevice::CPU,
        Provider::WebGpu => AllocationDevice::WEBGPU_BUFFER,
    };
    MemoryInfo::new(device, 0, AllocatorType::Device, MemoryType::Default)
        .expect("onnxruntime must describe the memory")
}

/// A session of `model` on `provider`.
///
/// # Panics
///
/// Where onnxruntime cannot load the model on the provider.
#[must_use]
pub fn opened(environment: &Environment, model: &Path, provider: Provider) -> Session {
    let builder = Session::builder(environment).expect("onnxruntime must build a session");
    let builder = match provider {
        Provider::Cpu => builder,
        #[cfg(feature = "webgpu")]
        Provider::WebGpu => builder
            .with_execution_providers([ort::ep::WebGPU::default().build().error_on_failure()])
            .expect("onnxruntime must take the WebGPU provider"),
        #[cfg(not(feature = "webgpu"))]
        Provider::WebGpu => panic!("WebGPU needs the oracle built with --features webgpu"),
    };
    let mut builder = builder;
    builder
        .commit_from_file(model)
        .unwrap_or_else(|e| panic!("{}: {e}", model.display()))
}

/// A decoder's graph and, where it takes no ids, the graph that embeds them,
/// which the CPU runs whatever runs the decoder: it gathers a row a token.
pub struct Sessions {
    decoder: Session,
    embedding: Option<Session>,
}

impl Sessions {
    /// The sessions of `decoder`, its graph run as `model` writes it.
    #[must_use]
    pub fn open(
        environment: &Environment,
        decoder: &Decoder,
        model: &Path,
        provider: Provider,
    ) -> Sessions {
        Sessions {
            decoder: opened(environment, model, provider),
            embedding: decoder
                .embedding
                .as_ref()
                .map(|path| opened(environment, path, Provider::Cpu)),
        }
    }
}

/// The inputs that say which tokens a step runs: `fresh`, after `seen` others.
fn token_inputs(
    embedding: Option<&mut Session>,
    fresh: &[i64],
    seen: usize,
) -> Vec<(&'static str, DynValue)> {
    let ids = int64(fresh.to_vec());
    let Some(session) = embedding else {
        return vec![("input_ids", ids)];
    };
    let mut out = session
        .run(ort::inputs!["input_ids" => ids])
        .expect("onnxruntime must embed the ids");
    let mut inputs: Vec<(&str, DynValue)> = ["inputs_embeds", "per_layer_inputs"]
        .map(|name| {
            (
                name,
                out.remove(name).expect("the embedding must return it"),
            )
        })
        .into();
    let positions = seen..seen + fresh.len();
    let positions = positions.map(|p| i64::try_from(p).expect("a position fits an i64"));
    inputs.push(("position_ids", int64(positions.collect())));
    let kept = Tensor::from_array((Vec::<i64>::new(), vec![1i64]));
    inputs.push((
        "num_logits_to_keep",
        kept.expect("onnxruntime must hold a scalar").into(),
    ));
    inputs
}

/// `values` as an int64 `[1, n]`.
///
/// # Panics
///
/// Where onnxruntime cannot hold them.
#[must_use]
pub fn int64(values: Vec<i64>) -> DynValue {
    let shape = vec![
        1,
        i64::try_from(values.len()).expect("a length fits an i64"),
    ];
    Tensor::from_array((shape, values))
        .expect("onnxruntime must hold the ids")
        .into()
}

/// The index of `scores`' greatest, the first of equal ones, and its lead over
/// the runner-up.
#[must_use]
pub fn pick(scores: &[f32]) -> (usize, f32) {
    let mut best = 0;
    for (v, score) in scores.iter().enumerate() {
        if *score > scores[best] {
            best = v;
        }
    }
    let second = scores
        .iter()
        .enumerate()
        .filter(|(v, _)| *v != best)
        .map(|(_, s)| *s)
        .fold(f32::NEG_INFINITY, f32::max);
    (best, scores[best] - second)
}

/// One step of `decoder` fed `fresh` after `seen` tokens, whose cache `caches`
/// holds as the step before returned it, or empty before the first. The cache
/// stays on `provider`'s device, and the logits too where `extra` names
/// outputs beyond those the decoder defines, which come back to the host.
///
/// # Panics
///
/// Where onnxruntime cannot run the step.
pub fn step(
    sessions: &mut Sessions,
    decoder: &Decoder,
    provider: Provider,
    fresh: &[i64],
    seen: usize,
    caches: &mut Vec<DynValue>,
    extra: &[&str],
) -> Vec<DynValue> {
    let tokens = token_inputs(sessions.embedding.as_mut(), fresh, seen);
    let session = &mut sessions.decoder;
    let mut binding = session
        .create_binding()
        .expect("onnxruntime must bind a session");
    let total = seen + fresh.len();
    for (name, value) in &tokens {
        binding
            .bind_input(*name, value)
            .expect("the tokens must bind");
    }
    binding
        .bind_input("attention_mask", &int64(vec![1; total]))
        .expect("attention_mask must bind");
    if decoder.cache_branch {
        let branch: DynValue = Tensor::from_array((vec![1i64], vec![seen > 0]))
            .expect("a bool must hold")
            .into();
        binding
            .bind_input("use_cache_branch", &branch)
            .expect("use_cache_branch must bind");
    }
    if caches.is_empty() {
        // A key and a value for each layer.
        *caches = (0..2 * decoder.empty_past.len())
            .map(|i| {
                let shape = decoder.empty_past[i / 2].to_vec();
                if decoder.half {
                    Tensor::from_array((shape, Vec::<f16>::new())).map(Into::into)
                } else {
                    Tensor::from_array((shape, Vec::<f32>::new())).map(Into::into)
                }
                .expect("an empty cache must hold")
            })
            .collect();
    }
    let pasts = cache_names(decoder, "past_key_values");
    for (name, cache) in pasts.iter().zip(caches.iter()) {
        binding.bind_input(name, cache).expect("a cache must bind");
    }
    let host = memory(Provider::Cpu);
    let device = memory(provider);
    let logits = if extra.is_empty() { &host } else { &device };
    binding
        .bind_output_to_device("logits", logits)
        .expect("the logits must bind");
    let presents = cache_names(decoder, "present");
    for name in &presents {
        binding
            .bind_output_to_device(name, &device)
            .expect("a cache must bind");
    }
    for name in extra {
        binding
            .bind_output_to_device(*name, &host)
            .expect("an output must bind");
    }
    let mut out = session
        .run_binding(&binding)
        .expect("onnxruntime must run the step");
    *caches = presents
        .iter()
        .map(|n| out.remove(n).expect("the step must return its cache"))
        .collect();
    let mut wanted = vec![
        out.remove("logits")
            .expect("the step must return its logits"),
    ];
    wanted.extend(extra.iter().map(|n| {
        out.remove(n)
            .expect("the step must return what it was bound")
    }));
    wanted
}

/// `past_key_values.{l}.key` and `.value` for each layer, or `present.…`.
fn cache_names(decoder: &Decoder, prefix: &str) -> Vec<String> {
    (0..decoder.empty_past.len())
        .flat_map(|l| ["key", "value"].map(|kind| format!("{prefix}.{l}.{kind}")))
        .collect()
}

/// The last position's logits of `logits`, `[1, n, vocab]`, as f32.
fn last_row(logits: &DynValue) -> Vec<f32> {
    let (shape, data): (Vec<i64>, Vec<f32>) = match logits.dtype().tensor_type() {
        Some(TensorElementType::Float32) => {
            let (shape, data) = logits.try_extract_tensor::<f32>().expect("float logits");
            (shape.to_vec(), data.to_vec())
        }
        Some(TensorElementType::Float16) => {
            let (shape, data) = logits.try_extract_tensor::<f16>().expect("half logits");
            (shape.to_vec(), data.iter().map(|v| v.to_f32()).collect())
        }
        other => panic!("no logits of {other:?}"),
    };
    let vocab = usize::try_from(shape[2]).expect("a vocabulary has a size");
    data[data.len() - vocab..].to_vec()
}

/// A continuation: the tokens greedy decoding picked, the smallest lead of a
/// pick over the runner-up, the logits the first is picked from, and the
/// milliseconds the steps after the first took.
pub struct Continued {
    pub generated: Vec<i64>,
    pub lead: f32,
    pub first: Vec<f32>,
    pub ms_after_first: f64,
}

/// The `STEPS` tokens greedy decoding picks after `ids` from an empty cache, or
/// those up to the first of `ends`.
///
/// # Panics
///
/// Where onnxruntime cannot run a step.
#[must_use]
pub fn continued(
    sessions: &mut Sessions,
    decoder: &Decoder,
    provider: Provider,
    ids: &[i64],
    ends: &[i64],
) -> Continued {
    let mut generated: Vec<i64> = Vec::new();
    let mut lead = f32::INFINITY;
    let mut caches = Vec::new();
    let mut fresh = ids.to_vec();
    let mut seen = 0;
    let mut first = Vec::new();
    let mut started = Instant::now();
    while generated.len() < STEPS && !generated.last().is_some_and(|t| ends.contains(t)) {
        let [logits] = <[DynValue; 1]>::try_from(step(
            sessions,
            decoder,
            provider,
            &fresh,
            seen,
            &mut caches,
            &[],
        ))
        .unwrap_or_else(|_| unreachable!("a step without extras returns the logits alone"));
        let last = last_row(&logits);
        let (best, margin) = pick(&last);
        if generated.is_empty() {
            first.clone_from(&last);
            started = Instant::now();
        }
        seen += fresh.len();
        let best = i64::try_from(best).expect("a token fits an i64");
        generated.push(best);
        fresh = vec![best];
        lead = lead.min(margin);
    }
    Continued {
        generated,
        lead,
        first,
        ms_after_first: started.elapsed().as_secs_f64() * 1000.0,
    }
}

/// A prompt's entry in `generate.json`.
#[derive(Serialize)]
struct Reply {
    prompt: String,
    ids: Vec<i64>,
    generated: Vec<i64>,
    ms_per_token: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    webgpu_ms_per_token: Option<f64>,
}

#[derive(Serialize)]
struct GenerateJson<'a> {
    generate: &'a [Reply],
}

/// What `generate.json` records of an example.
pub struct Generate<'a> {
    pub example: &'a str,
    pub prompts: &'a [&'a str],
    /// The tokens that end a reply: the picks after one are noise two
    /// providers part on.
    pub ends: &'a [i64],
    pub export: Option<&'a str>,
    /// The file it writes, in the example's directory.
    pub name: &'a str,
    /// Where given, the file the logits the CPU picks each prompt's first token
    /// from go, little-endian f32s, a prompt after another.
    pub logits: Option<&'a str>,
    /// False leaves WebGPU out, for a model larger than the device.
    pub webgpu: bool,
}

/// The ids the example's `tokenize.json` records for `prompt`.
///
/// # Panics
///
/// Where `tokenize.json` does not record the prompt.
#[must_use]
pub fn recorded_ids(name: &str, prompt: &str) -> Vec<i64> {
    let path = example(name).join("tokenize.json");
    let recorded: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
    )
    .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    recorded["tokenize"]
        .as_array()
        .and_then(|all| all.iter().find(|t| t["text"] == prompt))
        .and_then(|t| t["ids"].as_array())
        .unwrap_or_else(|| panic!("{} must record {prompt:?}", path.display()))
        .iter()
        .map(|id| id.as_i64().expect("an id is an integer"))
        .collect()
}

/// Writes `g.name` in the example's directory: the tokens onnxruntime picks
/// after each prompt, from the prompt ids `tokenize.json` records, and how long
/// a token after the prompt's first took on the CPU and on WebGPU. Both
/// providers must pick the same tokens, each running the model as
/// [`exact`] writes it.
///
/// # Panics
///
/// Where a provider cannot run the model, or the two pick different tokens.
pub fn write_generated(environment: &Environment, g: &Generate) {
    let dir = example(g.example);
    let decoder = decoder(g.example, g.export);
    let ids = |prompt: &str| recorded_ids(g.example, prompt);
    let model = exact(&decoder.model);
    let run = |provider: Provider| -> Vec<Continued> {
        let mut sessions = Sessions::open(environment, &decoder, &model, provider);
        g.prompts
            .iter()
            .map(|prompt| {
                let c = continued(&mut sessions, &decoder, provider, &ids(prompt), g.ends);
                assert!(
                    c.generated.len() >= 2,
                    "the reply to {prompt:?} ends at its first token"
                );
                c
            })
            .collect()
    };
    let cpu = run(Provider::Cpu);
    let on_device = g.webgpu.then(|| run(Provider::WebGpu));
    #[allow(clippy::cast_precision_loss)]
    let per_token = |c: &Continued| c.ms_after_first / (c.generated.len() - 1) as f64;
    let replies: Vec<Reply> = g
        .prompts
        .iter()
        .enumerate()
        .map(|(i, prompt)| {
            let c = &cpu[i];
            let webgpu_ms_per_token = on_device.as_ref().map(|w| {
                assert_eq!(
                    w[i].generated, c.generated,
                    "WebGPU and the CPU pick apart after {prompt:?}"
                );
                per_token(&w[i])
            });
            Reply {
                prompt: (*prompt).to_string(),
                ids: ids(prompt),
                generated: c.generated.clone(),
                ms_per_token: per_token(c),
                webgpu_ms_per_token,
            }
        })
        .collect();
    write_json(&dir.join(g.name), &GenerateJson { generate: &replies });
    if let Some(logits) = g.logits {
        let bytes: Vec<u8> = cpu
            .iter()
            .flat_map(|c| c.first.iter().flat_map(|v| v.to_le_bytes()))
            .collect();
        std::fs::write(dir.join(logits), bytes).expect("the logits must be writable");
    }
    let lead = cpu.iter().map(|c| c.lead).fold(f32::INFINITY, f32::min);
    println!("smallest lead of a greedy pick over the runner-up: {lead}");
    for r in &replies {
        let device = r
            .webgpu_ms_per_token
            .map_or_else(String::new, |w| format!(", {w:.1} on WebGPU"));
        println!(
            "{:?} -> {:?} ({:.1} ms a token on the CPU{device})",
            r.prompt, r.generated, r.ms_per_token
        );
    }
}
