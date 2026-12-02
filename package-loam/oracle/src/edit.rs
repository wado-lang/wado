//! A model rewritten beside itself for onnxruntime to run: its graph edited,
//! every other field, the weights among them, kept. A rewrite is written next
//! to the model, so the external data it names resolves alike, and only where
//! it is missing or older than the model or the oracle writing it.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use prost::Message;

use crate::model::{Attr, INT64, Node, node, node_proto, value_info};
use crate::onnx::{GraphProto, ModelProto, NodeProto, OperatorSetIdProto};

fn modified(path: &Path) -> SystemTime {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// `model` with its `.onnx` extension replaced by `.{suffix}.onnx`.
fn beside(model: &Path, suffix: &str) -> PathBuf {
    let stem = model
        .file_stem()
        .expect("a model is a file")
        .to_string_lossy();
    model.with_file_name(format!("{stem}.{suffix}.onnx"))
}

/// Whether `out` is newer than `model` and the oracle that would write it.
fn current(out: &Path, model: &Path) -> bool {
    let Ok(written) = std::fs::metadata(out).and_then(|m| m.modified()) else {
        return false;
    };
    let oracle = std::env::current_exe().expect("the oracle must know its own path");
    written >= modified(model) && written >= modified(&oracle)
}

fn read(model: &Path) -> ModelProto {
    let bytes = std::fs::read(model).unwrap_or_else(|e| panic!("{}: {e}", model.display()));
    ModelProto::decode(bytes.as_slice()).unwrap_or_else(|e| panic!("{}: {e}", model.display()))
}

fn graph(model: &mut ModelProto) -> &mut GraphProto {
    model.graph.as_mut().expect("a model must hold a graph")
}

fn write(out: &Path, model: &ModelProto) {
    std::fs::write(out, model.encode_to_vec()).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
}

/// The path of `model` with every node's `accuracy_level` attribute removed;
/// `model` itself where no node sets one. At level 4, onnxruntime's CPU
/// quantizes a `MatMulNBits` input to int8, which moves gpt-oss-20b's logits by
/// up to 1.9 and flips which experts a token routes to where two score within a
/// few f16 ulps. Loam computes the product in f32, so an oracle holding it to
/// the tokens onnxruntime picks runs the operator at its default, as exact as
/// the input's float.
#[must_use]
pub fn exact(model: &Path) -> PathBuf {
    let out = beside(model, "exact");
    if current(&out, model) {
        return out;
    }
    let mut proto = read(model);
    let mut removed = 0;
    for n in &mut graph(&mut proto).node {
        let before = n.attribute.len();
        n.attribute.retain(|a| a.name() != "accuracy_level");
        removed += before - n.attribute.len();
    }
    if removed == 0 {
        return model.to_path_buf();
    }
    write(&out, &proto);
    out
}

/// How the appended nodes pick the greatest of the last position's logits.
/// Each keeps the first of equal scores, as `ArgMax` does, and suits one
/// provider.
#[derive(Clone, Copy)]
pub enum Pick {
    /// For WebGPU: the best of each block, then the best of those. Its
    /// `ArgMax` over a whole vocabulary runs 2.3 times as long as reading the
    /// logits back.
    Blocks,
    /// For CUDA: a `TopK` of one. Its `ArgMax` and `ReduceMax` need cuDNN,
    /// which `fetch_onnxruntime_cuda.sh` does not fetch.
    TopK,
}

impl Pick {
    /// # Panics
    ///
    /// Where `name` is neither form's.
    #[must_use]
    pub fn named(name: &str) -> Pick {
        match name {
            "blocks" => Pick::Blocks,
            "topk" => Pick::TopK,
            other => panic!("a pick is blocks or topk, not {other}"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Pick::Blocks => "blocks",
            Pick::TopK => "topk",
        }
    }
}

/// The output the appended nodes write: the next token, as an int64 `[1, 1]`.
pub const NEXT: &str = "loam.next";

/// The path of `model`, whose logits have `vocab` scores a position, with its
/// greedy pick appended, so onnxruntime reads back the next token rather than
/// the logits, as Loam's `arg_max` option does.
#[must_use]
pub fn picking(model: &Path, vocab: i64, pick: Pick) -> PathBuf {
    let out = beside(model, &format!("picking-{}", pick.name()));
    if current(&out, model) {
        return out;
    }
    let mut proto = read(model);
    let version = default_opset(&proto);
    let mut nodes = last_row();
    nodes.extend(match pick {
        Pick::Blocks => block_nodes(vocab, version),
        Pick::TopK => topk_nodes(),
    });
    let graph = graph(&mut proto);
    graph.node.extend(nodes.iter().map(|made| NodeProto {
        name: Some(made.outputs[0].clone()),
        ..node_proto(made)
    }));
    graph.output.push(value_info(NEXT, INT64, None));
    write(&out, &proto);
    out
}

/// The version of the default operator set `model` imports.
fn default_opset(model: &ModelProto) -> i64 {
    model
        .opset_import
        .iter()
        .find(|o| matches!(o.domain(), "" | "ai.onnx"))
        .map(OperatorSetIdProto::version)
        .expect("the model must import the default operator set")
}

fn n(name: &str) -> String {
    format!("loam.pick.{name}")
}

fn pick_node(op: &str, inputs: &[&str], outputs: &[&str], attrs: &[(&str, Attr)]) -> Node {
    let named = |names: &[&str]| -> Vec<String> {
        names
            .iter()
            .map(|s| {
                if *s == "logits" || *s == NEXT {
                    (*s).to_string()
                } else {
                    n(s)
                }
            })
            .collect()
    };
    let inputs = named(inputs);
    let outputs = named(outputs);
    let inputs: Vec<&str> = inputs.iter().map(String::as_str).collect();
    let outputs: Vec<&str> = outputs.iter().map(String::as_str).collect();
    node(op, &inputs, &outputs, attrs)
}

fn ints(name: &str, values: &[i64]) -> Node {
    pick_node(
        "Constant",
        &[],
        &[name],
        &[("value_ints", Attr::Ints(values.to_vec()))],
    )
}

/// The nodes writing `last`, the last position of `logits`, `[1, 1, vocab]`.
fn last_row() -> Vec<Node> {
    vec![
        ints("axis", &[1]),
        ints("one", &[1]),
        ints("end", &[(1 << 53) - 1]),
        ints("pair", &[1, 1]),
        pick_node("Shape", &["logits"], &["dims"], &[]),
        pick_node("Gather", &["dims", "axis"], &["rows"], &[]),
        pick_node("Sub", &["rows", "one"], &["from"], &[]),
        pick_node("Slice", &["logits", "from", "end", "axis"], &["last"], &[]),
    ]
}

fn topk_nodes() -> Vec<Node> {
    vec![
        pick_node(
            "TopK",
            &["last", "one"],
            &["score", "token"],
            &[("axis", Attr::Int(-1))],
        ),
        pick_node("Reshape", &["token", "pair"], &[NEXT], &[]),
    ]
}

/// From opset 18, `ReduceMax` reads its axes as an input rather than an
/// attribute.
fn block_nodes(vocab: i64, version: i64) -> Vec<Node> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let bound = (vocab as f64).sqrt() as i64;
    let blocks = (2..=bound).rev().find(|d| vocab % d == 0).unwrap_or(1);
    let width = vocab / blocks;
    let keep = |v| ("keepdims", Attr::Int(v));
    vec![
        ints("grid", &[blocks, width]),
        pick_node(
            "Constant",
            &[],
            &["width"],
            &[("value_int", Attr::Int(width))],
        ),
        pick_node("Reshape", &["last", "grid"], &["blocks"], &[]),
        pick_node(
            "ArgMax",
            &["blocks"],
            &["inner"],
            &[("axis", Attr::Int(1)), keep(0)],
        ),
        if version >= 18 {
            pick_node("ReduceMax", &["blocks", "axis"], &["peaks"], &[keep(0)])
        } else {
            pick_node(
                "ReduceMax",
                &["blocks"],
                &["peaks"],
                &[("axes", Attr::Ints(vec![1])), keep(0)],
            )
        },
        pick_node(
            "ArgMax",
            &["peaks"],
            &["block"],
            &[("axis", Attr::Int(0)), keep(0)],
        ),
        pick_node(
            "Gather",
            &["inner", "block"],
            &["within"],
            &[("axis", Attr::Int(0))],
        ),
        pick_node("Mul", &["block", "width"], &["start"], &[]),
        pick_node("Add", &["start", "within"], &["token"], &[]),
        pick_node("Reshape", &["token", "pair"], &[NEXT], &[]),
    ]
}
