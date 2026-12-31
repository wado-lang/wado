//! Writes operators/<case>.onnx under the directory it is given, one model per
//! case of an operator Loam lowers, over static shapes and with the attributes
//! and edge values where an implementation's reading is least safe. Beside each
//! goes <case>.txt: the inputs the case fed, and what onnxruntime computed from
//! them, which Loam is held to. A case onnxruntime departs from the operator's
//! definition on, or does not run, is marked `exact`, and the definition,
//! computed here, writes its output instead.
//!
//! It also writes the Wado that runs the cases of each `Family`:
//! operators/cases/<family>.wado, which every backend's tests read, and the
//! tests of each `Device`. `CpuBackend`'s are operators/<family>_test.wado,
//! written by hand.
//!
//!   mise run loam-oracle-operators

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    // The definitions are written in their operators' notation.
    clippy::many_single_char_names,
    clippy::similar_names
)]

mod algebra;
mod attention;
mod block_format;
mod block_product;
mod classical;
mod codebook;
mod contrib;
mod contrib_attention;
mod contrib_quantization;
mod decoded_images;
mod definition;
mod dynamic_sparse_attention;
mod encoded_searches;
mod experts;
mod fused_activation;
mod gate;
mod group_attention;
mod image;
mod indexing;
mod integer;
mod kept;
mod layout;
mod linear_attention;
mod loops;
mod low_rank;
mod moved_texts;
mod normalization;
mod packed;
mod packed_indexer;
mod packed_weight;
mod paged_attention;
mod quantization;
mod recurrence;
mod reduction;
mod region;
mod searches;
mod sequences;
mod signal;
mod sparse_attention;
mod sparse_indexer;
mod state_space;
mod support_vector;
mod texts;
mod tokens;
mod tree;
mod window;

use std::fmt::Write;
use std::path::PathBuf;

use half::f16;
use loam_oracle::generated::Generated;
use loam_oracle::model::{
    Attr, BFLOAT16, BOOL, Dim, FLOAT, FLOAT8E4M3FN, FLOAT16, Graph, INT8, INT16, INT32, INT64,
    Node, UINT8, UINT16, UINT32, f32_tensor, held_sparse, model_proto, node, tensor_attr,
    tensor_proto, value_info,
};
use loam_oracle::{onnxruntime, single_threaded};
use ort::environment::Environment;
use ort::memory::MemoryInfo;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::{DynValue, Tensor, TensorElementType, TensorValueType};

use block_product::gathered;

/// A graph input or initializer: its element type, its dims, and its elements,
/// which a float input takes from `halves` where it names none.
#[derive(Clone)]
struct T {
    ty: i32,
    dims: Vec<i64>,
    values: Option<Elements>,
}

impl T {
    /// The elements a case feeds it.
    fn fed(&self) -> Elements {
        self.values
            .clone()
            .unwrap_or_else(|| Elements::Float(halves(count(&self.dims))))
    }
}

/// A tensor's elements: a float's as the f64 that holds every f32 and f16
/// exactly, and an integer's or a bool's exactly.
#[derive(Clone)]
enum Elements {
    Float(Vec<f64>),
    Int(Vec<i64>),
}

impl Elements {
    fn floats(&self) -> &[f64] {
        match self {
            Elements::Float(v) => v,
            Elements::Int(_) => panic!("the elements are integers"),
        }
    }
    fn ints(&self) -> &[i64] {
        match self {
            Elements::Int(v) => v,
            Elements::Float(_) => panic!("the elements are floats"),
        }
    }
    /// Every element as an f64, which holds each integer exactly below 2^53.
    fn reals(&self) -> Vec<f64> {
        match self {
            Elements::Float(v) => v.clone(),
            Elements::Int(v) => v
                .iter()
                .map(|i| {
                    assert!(
                        i.unsigned_abs() <= 1 << 53,
                        "{i} is past what an f64 holds exactly"
                    );
                    *i as f64
                })
                .collect(),
        }
    }
}

fn float(dims: &[i64]) -> T {
    T {
        ty: FLOAT,
        dims: dims.to_vec(),
        values: None,
    }
}
fn floats(dims: &[i64], values: &[f64]) -> T {
    T {
        ty: FLOAT,
        dims: dims.to_vec(),
        values: Some(Elements::Float(values.to_vec())),
    }
}
/// A tensor of the integer or bool element type `ty`.
fn integers(ty: i32, dims: &[i64], values: &[i64]) -> T {
    T {
        ty,
        dims: dims.to_vec(),
        values: Some(Elements::Int(values.to_vec())),
    }
}
fn int32(dims: &[i64], values: &[i64]) -> T {
    integers(INT32, dims, values)
}
fn int64(dims: &[i64], values: &[i64]) -> T {
    integers(INT64, dims, values)
}

fn count(dims: &[i64]) -> usize {
    dims.iter().product::<i64>() as usize
}

/// Multiples of 0.5 from -3 to 3, in an order no axis repeats: every float a
/// case feeds is exact, 0 and the negatives among them.
fn halves(count: usize) -> Vec<f64> {
    (0..count)
        .map(|i| (((i * 7) % 13) as f64 - 6.0) / 2.0)
        .collect()
}

/// Named tensors, in the order a model lists them.
type Named = Vec<(String, T)>;

fn named(list: &[(&str, T)]) -> Named {
    list.iter()
        .map(|(n, t)| ((*n).to_string(), t.clone()))
        .collect()
}

/// What a case runs on onnxruntime instead, where onnxruntime does not run the
/// case's graph as written: each field replaces the case's own.
#[derive(Clone, Default)]
struct Oracle {
    inits: Option<Named>,
    nodes: Option<Vec<Node>>,
    opset: Option<i64>,
    out: Option<i32>,
    /// The float inputs onnxruntime writes in place, each with the output it
    /// becomes.
    in_place: InPlace,
}

type InPlace = Vec<(&'static str, &'static str)>;

/// A case computes `Y`. `inputs` are fed and `inits` are initializers.
#[derive(Clone)]
struct Spec {
    inputs: Named,
    inits: Named,
    nodes: Vec<Node>,
    out: i32,
    opset: i64,
    domains: Vec<(&'static str, i64)>,
    oracle: Option<Oracle>,
    exact: Option<Definition>,
    /// Whether how a device rounds decides what the case computes past any
    /// tolerance, such as a NaN or a truncated element, so no device is held to
    /// it.
    rounding_decides: bool,
    /// The bytes of experts the pools hold, as an `i64` in Wado, where they do
    /// not hold every one.
    budget: Option<&'static str>,
    /// Whether the run counts how long a tensor of the case is, so that Loam's
    /// module takes a program for each stage and has no `build`.
    is_counted: bool,
    /// The initializer the case's model holds as a sparse tensor. Such a case
    /// runs its definition, since onnxruntime feeds an operator no sparse
    /// initializer.
    sparse: Option<&'static str>,
}

/// A backend whose tests this writes. `CpuBackend`'s are written by hand.
#[derive(Clone, Copy)]
enum Device {
    Pjrt,
    WebGpu,
}

impl Device {
    /// The name the tests' file and function take.
    fn name(self) -> &'static str {
        match self {
            Device::Pjrt => "pjrt",
            Device::WebGpu => "webgpu",
        }
    }

<<<<<<< HEAD
    /// How far the device's specification lets it sit from what `node` computes
    /// over the inputs the cases feed, `largest` the greatest magnitude among
    /// them, where that is past the conformance tests' `TOLERANCE`.
    fn admitted(self, node: &Node, largest: f32) -> Option<f32> {
        match self {
            // StableHLO bounds no error, so XLA is held to `TOLERANCE`.
            Device::Pjrt => None,
            Device::WebGpu => wgsl_admits(node, largest),
||||||| aa2e5b1e7c5c
    /// The attribute giving each of its tests longer than `wado test` does. A
    /// software driver compiles each shader on the processors that compile the
    /// other tests' modules.
    fn time_limit(self) -> &'static str {
        match self {
            Device::Pjrt => "",
            Device::WebGpu => "#[timeout(seconds = 60)]\n",
        }
    }

    /// How far the device's specification lets it sit from what `node` computes
    /// over the inputs the cases feed, `largest` the greatest magnitude among
    /// them, where that is past the conformance tests' `TOLERANCE`.
    fn admitted(self, node: &Node, largest: f32) -> Option<f32> {
        match self {
            // StableHLO bounds no error, so XLA is held to `TOLERANCE`.
            Device::Pjrt => None,
            Device::WebGpu => wgsl_admits(node, largest),
        }
    }
=======
    /// The attribute giving each of its tests longer than `wado test` does. A
    /// software driver compiles each shader on the processors that compile the
    /// other tests' modules.
    fn time_limit(self) -> &'static str {
        match self {
            Device::Pjrt => "",
            Device::WebGpu => "#[timeout(seconds = 60)]\n",
>>>>>>> origin/main
        }
    }
}

<<<<<<< HEAD
/// The attribute giving each device test longer than `wado test` does. A test
/// compiles its case for the device, by XLA or a software driver, on the
/// processors that compile the other tests' modules.
const TIME_LIMIT: &str = "#[timeout(seconds = 60)]\n";

/// `Device::admitted` by WGSL's accuracy of its built-in functions.
fn wgsl_admits(node: &Node, largest: f32) -> Option<f32> {
    let gelu_by_tanh = || match node.op.as_str() {
        "com.microsoft.FastGelu" => true,
        "Gelu" => matches!(node.attr("approximate"), Some(Attr::Str(a)) if a == "tanh"),
        _ => false,
    };
    match node.op.as_str() {
        // An absolute 2^-11 for `sin` and `cos`, and 4096 ULP for `atan`, which
        // `asin` and `acos` inherit. A window weighs its cosines by less than 1.
        "Sin" | "Cos" | "Atan" | "Asin" | "Acos" | "HannWindow" | "HammingWindow"
        | "BlackmanWindow" => Some(5e-4),
        // `sin / cos`, which the cases feed 1.5, where `cos` is 0.07.
        "Tan" => Some(8e-3),
        // An absolute 1e-5 for `tanh`. The rest inherit from `exp` and `log`, an
        // `asinh` below 0 from the `log` of a difference.
        "Tanh" | "Sinh" | "Cosh" | "Asinh" | "Acosh" | "Atanh" => Some(5e-5),
        // These multiply a `tanh` by their operand.
        op if op == "Mish" || gelu_by_tanh() => Some(1e-5 * largest.max(5.0)),
        "Attention" | "com.microsoft.GroupQueryAttention" if node.attr("softcap").is_some() => {
            Some(5e-5)
        }
        _ if matches!(node.attr("activation"), Some(Attr::Str(a)) if a == "Tanh") => Some(5e-5),
        _ => None,
    }
}

/// A score the bias cancels leaves the rounding of the rotation behind it, up
/// to 1.5e-6 on either device.
const ROTARY_BIAS: f32 = 2e-6;

/// WGSL lets a shader reassociate a sum, and `(x - m) - l` taken as
/// `x - (m + l)` rounds at `m`: an ulp of the 1000 `LogSoftmaxFar` feeds.
const LOG_SOFTMAX_FAR: f32 = 6.2e-5;

/// `QMoE` sums terms of either sign to values far smaller than the terms, so
/// the order a device sums them in moves an output by up to 6.1e-6.
const QMOE: f32 = 1e-5;

/// The second token of `QMoeLayers` is ill-conditioned: its layers clamp and
/// cancel, so the order a pass sums its experts in moves it by up to 1.7e-4.
const QMOE_LAYERS: f32 = 4e-4;

||||||| aa2e5b1e7c5c
/// `Device::admitted` by WGSL's accuracy of its built-in functions.
fn wgsl_admits(node: &Node, largest: f32) -> Option<f32> {
    let gelu_by_tanh = || match node.op.as_str() {
        "com.microsoft.FastGelu" => true,
        "Gelu" => matches!(node.attr("approximate"), Some(Attr::Str(a)) if a == "tanh"),
        _ => false,
    };
    match node.op.as_str() {
        // An absolute 2^-11 for `sin` and `cos`, and 4096 ULP for `atan`, which
        // `asin` and `acos` inherit. A window weighs its cosines by less than 1.
        "Sin" | "Cos" | "Atan" | "Asin" | "Acos" | "HannWindow" | "HammingWindow"
        | "BlackmanWindow" => Some(5e-4),
        // `sin / cos`, which the cases feed 1.5, where `cos` is 0.07.
        "Tan" => Some(8e-3),
        // An absolute 1e-5 for `tanh`. The rest inherit from `exp` and `log`, an
        // `asinh` below 0 from the `log` of a difference.
        "Tanh" | "Sinh" | "Cosh" | "Asinh" | "Acosh" | "Atanh" => Some(5e-5),
        // These multiply a `tanh` by their operand.
        op if op == "Mish" || gelu_by_tanh() => Some(1e-5 * largest.max(5.0)),
        "Attention" | "com.microsoft.GroupQueryAttention" if node.attr("softcap").is_some() => {
            Some(5e-5)
        }
        _ if matches!(node.attr("activation"), Some(Attr::Str(a)) if a == "Tanh") => Some(5e-5),
        _ => None,
    }
}

/// A score the bias cancels leaves the rounding of the rotation behind it, up
/// to 1.5e-6 on either device.
const ROTARY_BIAS: f32 = 2e-6;

/// WGSL lets a shader reassociate a sum, and `(x - m) - l` taken as
/// `x - (m + l)` rounds at `m`: an ulp of the 1000 `LogSoftmaxFar` feeds.
const LOG_SOFTMAX_FAR: f32 = 6.2e-5;

/// `QMoE` sums terms of either sign to values far smaller than the terms, so
/// the order a device sums them in moves an output by up to 6.1e-6.
const QMOE: f32 = 1e-5;

/// The second token of `QMoeLayers` is ill-conditioned: its layers clamp and
/// cancel, so the order a pass sums its experts in moves it by up to 1.7e-4.
const QMOE_LAYERS: f32 = 4e-4;

=======
>>>>>>> origin/main
/// An operator's definition, computing case `c`'s output from the tensors
/// `given` names.
type Definition = fn(c: &Spec, given: &Named) -> Values;

impl Spec {
    fn new(inputs: &[(&str, T)], nodes: Vec<Node>) -> Spec {
        Spec {
            inputs: named(inputs),
            inits: Vec::new(),
            nodes,
            out: FLOAT,
            opset: 13,
            domains: Vec::new(),
            oracle: None,
            exact: None,
            rounding_decides: false,
            budget: None,
            is_counted: false,
            sparse: None,
        }
    }
    fn sparse(mut self, initializer: &'static str) -> Spec {
        self.sparse = Some(initializer);
        self
    }
    fn counted(mut self) -> Spec {
        self.is_counted = true;
        self
    }
    fn inits(mut self, inits: &[(&str, T)]) -> Spec {
        self.inits = named(inits);
        self
    }
    fn out(mut self, out: i32) -> Spec {
        self.out = out;
        self
    }
    fn opset(mut self, opset: i64) -> Spec {
        self.opset = opset;
        self
    }
    fn microsoft(mut self) -> Spec {
        self.domains = vec![("com.microsoft", 1)];
        self
    }
    /// Of `ai.onnx.ml`, at `version`.
    fn learned(mut self, version: i64) -> Spec {
        self.domains = vec![("ai.onnx.ml", version)];
        self
    }
    fn exact(mut self, definition: Definition) -> Spec {
        self.exact = Some(definition);
        self
    }
    fn decided_by_rounding(mut self) -> Spec {
        self.rounding_decides = true;
        self
    }
    /// The case, which onnxruntime runs by `nodes`, over `inits` besides its own.
    fn by(mut self, inits: &[(&str, T)], nodes: Vec<Node>) -> Spec {
        self.oracle = Some(Oracle {
            inits: Some([self.inits.clone(), named(inits)].concat()),
            nodes: Some(nodes),
            ..Oracle::default()
        });
        self
    }
    /// The initializers and the nodes onnxruntime runs of a case `by` gave them.
    fn definition(&mut self) -> (&mut Named, &mut Vec<Node>) {
        let Some(Oracle {
            inits: Some(inits),
            nodes: Some(nodes),
            ..
        }) = &mut self.oracle
        else {
            panic!("the case runs its definition");
        };
        (inits, nodes)
    }
    fn holding(mut self, budget: &'static str) -> Spec {
        self.budget = Some(budget);
        self
    }
    /// Whether no node rounds an element it outputs.
    fn rounds_nothing(&self) -> bool {
        self.nodes.iter().all(rounds_nothing)
    }
    /// Whether the specification of `device` settles what the case computes.
    /// WGSL lets a shader assume that no operand is a NaN.
    fn settled_on(&self, device: Device) -> bool {
        let settled = match device {
            Device::Pjrt => true,
            Device::WebGpu => !self.feeds_nan(),
        };
        settled && !self.rounding_decides
    }
    fn feeds_nan(&self) -> bool {
        self.inputs.iter().chain(&self.inits).any(
            |(_, t)| matches!(&t.values, Some(Elements::Float(v)) if v.iter().any(|e| e.is_nan())),
        )
    }
}

/// Whether `node` selects, moves, compares or negates its operands' elements,
/// or fills a value it is given, or rounds each to the one nearest value its
/// type holds. `Shrink` is among them because every bias the cases feed it
/// subtracts exactly. An integer output is held exactly whatever this says.
fn rounds_nothing(node: &Node) -> bool {
    match node.op.as_str() {
        "Abs" | "And" | "BitCast" | "BitShift" | "BitwiseAnd" | "BitwiseNot" | "BitwiseOr"
        | "BitwiseXor" | "Cast" | "CastLike" | "Ceil" | "CenterCropPad" | "Compress"
        | "EyeLike" | "OneHot" | "RemovePadding" | "TopK" | "Trilu" | "Unique" | "Clip"
        | "Concat" | "Constant" | "ConstantOfShape" | "DepthToSpace" | "Dropout" | "Equal"
        | "Expand" | "Flatten" | "Floor" | "Gather" | "GatherElements" | "GatherND"
        | "GlobalMaxPool" | "Greater" | "GreaterOrEqual" | "Hardmax" | "Identity" | "IsInf"
        | "IsNaN" | "Less" | "LessOrEqual" | "Max" | "MaxPool" | "MaxRoiPool" | "Min" | "Mod"
        | "Neg" | "Not" | "Or" | "Pad" | "ReduceMax" | "ReduceMin" | "Relu" | "Reshape"
        | "ReverseSequence" | "Round" | "Scatter" | "Shape" | "Shrink" | "Sign" | "Size"
        | "Slice" | "SpaceToDepth" | "Split" | "Squeeze" | "TensorScatter" | "ThresholdedRelu"
        | "Tile" | "Transpose" | "Unsqueeze" | "Where" | "Xor" => true,
        "ScatterElements" | "ScatterND" => node.attr("reduction").is_none(),
        "ReduceProd" | "ReduceSum" => node.attr("noop_with_empty_axes").is_some(),
        op => op == "com.microsoft.MaxpoolWithMask",
    }
}

fn i(v: i64) -> Attr {
    Attr::Int(v)
}
fn f(v: f64) -> Attr {
    Attr::Float(v)
}
fn s(v: &str) -> Attr {
    Attr::Str(v.to_string())
}
fn ints(v: &[i64]) -> Attr {
    Attr::Ints(v.to_vec())
}
fn to(t: i32) -> (&'static str, Attr) {
    ("to", i(i64::from(t)))
}

/// One node writing `Y`.
fn one(op: &str, inputs: &[&str], attrs: &[(&str, Attr)]) -> Vec<Node> {
    vec![node(op, inputs, &["Y"], attrs)]
}

/// The case `c`, whose one node writes `Y`, over halves: each of `floats` cast
/// to f16 before the node, and its f16 result cast back. A node of halves
/// computes in f32 and rounds its result once. onnxruntime drops that rounding
/// where a Cast back to f32 follows, so it runs the graph that ends at the f16
/// output.
fn over_halves(c: Spec, floats: &[&str]) -> Spec {
    let held: Vec<(&str, i32)> = floats.iter().map(|n| (*n, FLOAT16)).collect();
    narrowed(c, &held)
}

/// `over_halves` where `held` names the element each operand is cast to.
fn narrowed(c: Spec, held: &[(&str, i32)]) -> Spec {
    let casts: Vec<Node> = held
        .iter()
        .map(|(n, element)| node("Cast", &[n], &[&format!("H{n}")], &[to(*element)]))
        .collect();
    let [only] = c.nodes.as_slice() else {
        panic!("a case over halves must hold one node")
    };
    assert!(
        !only.inputs.iter().any(|i| i == "S"),
        "the node's own output is S"
    );
    let writing = |output: &str| {
        let mut n = only.clone();
        n.inputs = n
            .inputs
            .iter()
            .map(|i| {
                if held.iter().any(|(n, _)| n == i) {
                    format!("H{i}")
                } else {
                    i.clone()
                }
            })
            .collect();
        n.outputs = n
            .outputs
            .iter()
            .map(|o| {
                if o == "Y" {
                    output.to_string()
                } else {
                    o.clone()
                }
            })
            .collect();
        n
    };
    let mut nodes = casts.clone();
    nodes.push(writing("S"));
    nodes.push(node("Cast", &["S"], &["Y"], &[to(FLOAT)]));
    let mut oracle_nodes = casts;
    oracle_nodes.push(writing("Y"));
    Spec {
        nodes,
        oracle: Some(Oracle {
            nodes: Some(oracle_nodes),
            out: Some(FLOAT16),
            ..Oracle::default()
        }),
        ..c
    }
}

/// The case `c`, over halves where `half`, as `over_halves` makes it, which
/// onnxruntime runs by the `nodes` of the operator's definition, as `held_in`
/// does. They write `M`, which is rounded once.
fn defined(c: Spec, half: bool, inits: &[(&str, T)], nodes: &[Node]) -> Spec {
    let element = if half { FLOAT16 } else { FLOAT };
    let mut nodes = nodes.to_vec();
    nodes.push(node("Cast", &["M"], &["MH"], &[to(element)]));
    nodes.push(node("Cast", &["MH"], &["Y"], &[to(FLOAT)]));
    held_in(c, |_| element, inits, &nodes)
}

/// The case `c`, each operand it is fed held in the element `element` gives it,
/// which onnxruntime runs by the `nodes` of the operator's definition. They read
/// operand `A` in f32 as `WA`, and write `Y` in f32.
fn held_in(c: Spec, element: impl Fn(&str) -> i32, inits: &[(&str, T)], nodes: &[Node]) -> Spec {
    let names: Vec<String> = c.inputs.iter().map(|(n, _)| n.clone()).collect();
    let held: Vec<(&str, i32)> = names.iter().map(|n| (n.as_str(), element(n))).collect();
    let mut all = Vec::new();
    for (n, element) in &held {
        let [narrow, wide] = ["H", "W"].map(|step| format!("{step}{n}"));
        all.push(node("Cast", &[n], &[&narrow], &[to(*element)]));
        all.push(node("Cast", &[&narrow], &[&wide], &[to(FLOAT)]));
    }
    all.extend_from_slice(nodes);
    let case = if held.iter().all(|(_, element)| *element == FLOAT) {
        c
    } else {
        narrowed(c, &held)
    };
    Spec {
        oracle: Some(Oracle {
            inits: Some(named(inits)),
            nodes: Some(all),
            ..Oracle::default()
        }),
        ..case
    }
}

/// The case of `op` over one operand of halves.
fn unary(op: &str, attrs: &[(&str, Attr)]) -> Spec {
    Spec::new(&[("A", float(&[2, 3]))], one(op, &["A"], attrs))
}

/// The case of an operator of any number of operands over three, which
/// broadcast to the first's shape from each side.
fn of_three(op: &str) -> Spec {
    Spec::new(
        &[
            ("A", float(&[2, 3])),
            ("B", float(&[3])),
            ("C", float(&[2, 1])),
        ],
        one(op, &["A", "B", "C"], &[]),
    )
}

fn binary(op: &str, a: &[i64], b: &[i64]) -> Spec {
    Spec::new(
        &[("A", float(a)), ("B", float(b))],
        one(op, &["A", "B"], &[]),
    )
}

/// Clip's bounds are scalars, each optional; a lower one past the upper yields
/// the upper.
fn clip(bounds: &[(&str, T)], names: &[&str]) -> Spec {
    let mut operands = vec!["A"];
    operands.extend_from_slice(names);
    Spec::new(&[("A", float(&[2, 3]))], one("Clip", &operands, &[])).inits(bounds)
}

/// Neither a product past a half's range nor an alpha no half holds is rounded
/// on the way.
fn half_gemm(a: f64, b: f64, c: Option<f64>, attrs: &[(&str, Attr)]) -> Spec {
    let mut operands = vec!["A", "B"];
    let mut inputs = vec![("A", floats(&[1, 1], &[a])), ("B", floats(&[1, 1], &[b]))];
    if let Some(c) = c {
        operands.push("C");
        inputs.push(("C", floats(&[1, 1], &[c])));
    }
    over_halves(Spec::new(&inputs, one("Gemm", &operands, attrs)), &operands)
}

/// `halves` puts each lane's greatest at one index, and these move it about.
fn scattered(dims: &[i64]) -> T {
    let values: Vec<f64> = (0..count(dims))
        .map(|i| ((i * 5) % 7) as f64 - 3.0)
        .collect();
    floats(dims, &values)
}

/// `nodes`, whose last writes `M`, then `M` cast to the float `Y`, since the
/// boundary holds neither a bool nor a byte.
fn floated(mut nodes: Vec<Node>) -> Vec<Node> {
    nodes.push(node("Cast", &["M"], &["Y"], &[to(FLOAT)]));
    nodes
}

/// A bool or an int32 is cast back to what the boundary holds.
fn cast(to_type: i32, back: Option<i32>, values: Option<&[f64]>) -> Spec {
    let a = T {
        ty: FLOAT,
        dims: vec![2, 3],
        values: values.map(|v| Elements::Float(v.to_vec())),
    };
    let nodes = match back {
        None => one("Cast", &["A"], &[to(to_type)]),
        Some(back) => vec![
            node("Cast", &["A"], &["M"], &[to(to_type)]),
            node("Cast", &["M"], &["Y"], &[to(back)]),
        ],
    };
    Spec::new(&[("A", a)], nodes).out(back.unwrap_or(to_type))
}

/// onnxruntime computes a float16 node in float32 and rounds where a `Cast`
/// says to, so `a` holds values whose every intermediate is a half either way.
fn in_half(a: &[f64], nodes: Vec<Node>) -> Spec {
    let mut all = vec![node("Cast", &["A"], &["H"], &[to(FLOAT16)])];
    all.extend(nodes);
    all.push(node("Cast", &["S"], &["Y"], &[to(FLOAT)]));
    Spec::new(&[("A", floats(&[2, 3], a))], all)
        .inits(&[("C", floats(&[3], &[0.1, -65520.0, 1.000_488_281_25]))])
}

/// A half constant by its bit patterns, widened after the operand's elements.
fn half_constant(ty: i32, bits: &[u16]) -> Spec {
    let c = tensor_attr(
        "c",
        ty,
        &[4],
        bits.iter().flat_map(|v| v.to_le_bytes()).collect(),
    );
    Spec::new(
        &[("A", float(&[4]))],
        vec![
            node("Constant", &[], &["C"], &[("value", c)]),
            node("Cast", &["C"], &["D"], &[to(FLOAT)]),
            node("Concat", &["A", "D"], &["Y"], &[("axis", i(0))]),
        ],
    )
}

/// Squares past a half's range, normalized with each of `floats` a half.
fn half_norm(floats_: &[&str]) -> Spec {
    let c = Spec::new(
        &[("A", floats(&[2, 3], &[300.0, -400.0, 500.0, 1.0, 2.0, 3.0]))],
        one(
            "SimplifiedLayerNormalization",
            &["A", "C"],
            &[("epsilon", f(1e-5)), ("axis", i(-1))],
        ),
    )
    .inits(&[("C", floats(&[3], &[1.0, -0.5, 2.0]))])
    .opset(17);
    over_halves(c, floats_)
}

/// `SkipSimplifiedLayerNormalization` of A and its skip B, scaled by C and with a
/// bias D where `bias`. `output` names which result the case checks: the
/// normalization, 0, its mean, 1, one over its deviation, 2, or the sum it
/// normalizes, 3.
fn skip_norm(a: Option<&[f64]>, b: Option<&[f64]>, bias: bool, output: usize) -> Spec {
    let mut inits = vec![("C", floats(&[3], &[1.0, -0.5, 2.0]))];
    let mut operands = vec!["A", "B", "C"];
    if bias {
        inits.push(("D", floats(&[3], &[0.5, -1.0, 0.25])));
        operands.push("D");
    }
    let mut outputs = ["O", "", "", "Sum"];
    outputs[output] = "Y";
    let input = |values: Option<&[f64]>| T {
        ty: FLOAT,
        dims: vec![2, 3],
        values: values.map(|v| Elements::Float(v.to_vec())),
    };
    Spec::new(
        &[("A", input(a)), ("B", input(b))],
        vec![node(
            "com.microsoft.SkipSimplifiedLayerNormalization",
            &operands,
            &outputs,
            &[("epsilon", f(1e-5))],
        )],
    )
    .inits(&inits)
    .opset(17)
    .microsoft()
}

/// Where the two forms of `Gelu` part by more than 1%. Nearer 0 and above it they
/// part by less than the conformance tests tell apart, and below -4 the result is
/// too small to check beside the one at -2.5.
fn gelu_tail() -> T {
    floats(&[2, 3], &[-2.5, -3.0, -4.0, -3.5, -3.75, -2.75])
}

/// Elements whose cube is past a half's range, which would make the tanh form an
/// infinity. Beside them an error in the tail would not show.
fn gelu_far() -> T {
    floats(&[2, 2], &[3.0, 48.0, -48.0, 32.0])
}

/// `Gelu` over halves. In the tail `erf` or `tanh` nears -1, and one rounded to
/// a half would make the result 0.
fn half_gelu(approximate: &str, a: T) -> Spec {
    let c = Spec::new(
        &[("A", a)],
        one("Gelu", &["A"], &[("approximate", s(approximate))]),
    )
    .opset(20);
    over_halves(c, &["A"])
}

fn expand(dims: &[i64], shape: &[i64]) -> Spec {
    Spec::new(&[("A", float(dims))], one("Expand", &["A", "S"], &[]))
        .inits(&[("S", int64(&[shape.len() as i64], shape))])
}

/// `GroupQueryAttention` over `s` new positions after `past` cached ones, `heads`
/// query heads sharing `kv` key and value heads of `dim` elements. `rotary`
/// feeds cos and sin caches of 8 positions; `bias` an additive mask; `output`
/// names which of the three results the case checks; `sink` a logit per query
/// head, which joins each softmax's denominator. onnxruntime rotates a head of a
/// multiple of 16 elements only.
#[derive(Clone, Default)]
struct Gqa {
    s: i64,
    past: i64,
    heads: i64,
    kv: i64,
    dim: i64,
    attrs: Vec<(&'static str, Attr)>,
    rotary: bool,
    bias: Option<Vec<f64>>,
    sink: Option<Vec<f64>>,
    output: usize,
}

/// `f` of the angle that turns each pair of a head at each position.
fn turns([positions, pairs]: [i64; 2], f: fn(f64) -> f64) -> T {
    let mut values = Vec::new();
    for p in 0..positions {
        for i in 0..pairs {
            values.push(f(p as f64 / 10f64.powf(i as f64 / pairs as f64)));
        }
    }
    floats(&[positions, pairs], &values)
}

fn gqa(g: Gqa) -> Spec {
    let Gqa {
        s,
        past,
        heads,
        kv,
        dim,
        attrs,
        rotary,
        bias,
        sink,
        output,
    } = g;
    let total = past + s;
    let v: Vec<f64> = halves(count(&[s, kv, dim])).iter().map(|v| -v).collect();
    let mut inputs = vec![
        ("Q", float(&[1, s, heads * dim])),
        ("K", float(&[1, s, kv * dim])),
        ("V", floats(&[1, s, kv * dim], &v)),
        ("PK", float(&[1, kv, past, dim])),
        ("PV", float(&[1, kv, past, dim])),
    ];
    let mut inits = vec![
        ("L", integers(INT32, &[1], &[total - 1])),
        ("T", integers(INT32, &[], &[total])),
    ];
    // Each optional operand at its index, an absent one before it named ''.
    let mut operands = vec!["Q", "K", "V", "PK", "PV", "L", "T"];
    let mut at = |index: usize, name: &'static str| {
        while operands.len() < index {
            operands.push("");
        }
        operands.push(name);
    };
    if rotary {
        inits.push(("C", turns([8, dim / 2], f64::cos)));
        inits.push(("N", turns([8, dim / 2], f64::sin)));
        at(7, "C");
        at(8, "N");
    }
    if let Some(bias) = &bias {
        inputs.push(("B", floats(&[1, 1, s, total], bias)));
        at(10, "B");
    }
    if let Some(sink) = &sink {
        inits.push(("H", floats(&[heads], sink)));
        at(11, "H");
    }
    let mut outputs = ["O", "PKo", "PVo"];
    outputs[output] = "Y";
    let mut node_attrs = vec![("num_heads", i(heads)), ("kv_num_heads", i(kv))];
    node_attrs.extend(attrs);
    Spec::new(
        &inputs,
        vec![node(
            "com.microsoft.GroupQueryAttention",
            &operands,
            &outputs,
            &node_attrs,
        )],
    )
    .inits(&inits)
    .opset(17)
    .microsoft()
}

/// The lengths as gpt-oss's export computes them, from the mask's values: its
/// sum less one, as int32.
fn masked(spec: Spec, mask: &[i64]) -> Spec {
    let mut nodes = vec![
        node(
            "ReduceSum",
            &["M", "One"],
            &["Summed"],
            &[("keepdims", i(1))],
        ),
        node("Sub", &["Summed", "One"], &["Last"], &[]),
        node("Cast", &["Last"], &["L"], &[to(INT32)]),
    ];
    nodes.extend(spec.nodes.iter().cloned());
    let mut inputs = spec.inputs.clone();
    inputs.push(("M".to_string(), int64(&[1, mask.len() as i64], mask)));
    let mut inits: Named = spec
        .inits
        .iter()
        .filter(|(n, _)| n != "L")
        .cloned()
        .collect();
    inits.push(("One".to_string(), int64(&[1], &[1])));
    Spec {
        inputs,
        inits,
        nodes,
        ..spec
    }
}

/// The query, key and value packed in one operand, as gpt-oss's export gives
/// them: the query heads, then the key heads, then the value heads.
fn packed(spec: Spec) -> Spec {
    let dims = |n: &str| {
        spec.inputs
            .iter()
            .find(|(i, _)| i == n)
            .map(|(_, t)| t.dims.clone())
            .expect("a GQA case feeds Q and K")
    };
    let (q, k) = (dims("Q"), dims("K"));
    let mut inputs: Named = spec
        .inputs
        .iter()
        .filter(|(n, _)| !["Q", "K", "V"].contains(&n.as_str()))
        .cloned()
        .collect();
    inputs.push(("QKV".to_string(), float(&[1, q[1], q[2] + 2 * k[2]])));
    let nodes = spec
        .nodes
        .iter()
        .map(|n| {
            let mut n = n.clone();
            let rest = n.inputs[3..].to_vec();
            n.inputs = ["QKV", "", ""]
                .iter()
                .map(ToString::to_string)
                .chain(rest)
                .collect();
            n
        })
        .collect();
    Spec {
        inputs,
        nodes,
        ..spec
    }
}

/// Bytes spread over their range, apart for each `seed`, as packed weights.
fn bytes(dims: &[i64], seed: usize) -> T {
    let values: Vec<i64> = (0..count(dims))
        .map(|i| ((i * 37 + seed * 101) % 256) as i64)
        .collect();
    integers(UINT8, dims, &values)
}

fn scales(dims: &[i64]) -> T {
    let values: Vec<f64> = (0..count(dims))
        .map(|i| {
            let v = ((i % 5) as f64 - 2.0) / 4.0;
            if v == 0.0 { 0.125 } else { v }
        })
        .collect();
    floats(dims, &values)
}

/// `MatMulNBits` of `k` columns into 3 rows, of `bits` in blocks of `block`, with
/// packed zero points where `zeros` and a bias where `bias`.
fn nbits(k: i64, bits: i64, block: i64, zeros: bool, bias: bool) -> Spec {
    let blocks = (k + block - 1) / block;
    let mut inits = vec![
        ("B", bytes(&[3, blocks, block * bits / 8], 1)),
        ("S", scales(&[3, blocks])),
    ];
    let mut operands = vec!["A", "B", "S"];
    if zeros {
        inits.push(("Z", bytes(&[3, (blocks * bits + 7) / 8], 2)));
        operands.push("Z");
    }
    if bias {
        inits.push(("C", floats(&[3], &[0.5, -1.0, 2.0])));
        if !zeros {
            operands.push("");
        }
        operands.extend(["", "C"]);
    }
    Spec::new(
        &[("A", float(&[1, 2, k]))],
        one(
            "com.microsoft.MatMulNBits",
            &operands,
            &[
                ("K", i(k)),
                ("N", i(3)),
                ("bits", i(bits)),
                ("block_size", i(block)),
            ],
        ),
    )
    .inits(&inits)
    .microsoft()
}

/// `QMoE` of `tokens` rows of 32 values over 4 experts, `k` to a token, each a
/// `SwiGLU` of 32 between two products in 4 bits and blocks of 32, its gate and
/// up rows interleaved. `zeros` packs zero points and `bias` adds biases. The
/// router's logits are apart in each row, so the experts a token picks are not
/// left to a tie. A `layer` past the first names its router, its weights and
/// what it reads and writes after itself, and draws them anew.
#[allow(clippy::too_many_lines)]
fn qmoe(tokens: i64, zeros: bool, bias: bool, attrs: &[(&str, Attr)], layer: usize) -> Spec {
    let (experts, hidden, inter) = (4i64, 32i64, 32i64);
    let named = |n: &str| {
        if layer > 0 {
            format!("{n}_{layer}")
        } else {
            n.to_string()
        }
    };
    let logits: Vec<f64> = (0..count(&[tokens, experts]))
        .map(|i| (((i + layer) * 5) % 11) as f64 / 2.0 - 2.5 + i as f64 / 64.0)
        .collect();
    // Zero points of 0 to 3 under values of 0 to 15 leave nearly every value
    // positive, as the input and the scales are, so no sum cancels to a value
    // that f32 rounds far from the exact one, and the zero points alone set it.
    let row_scales = |dims: &[i64]| {
        if zeros {
            let values: Vec<f64> = (0..count(dims))
                .map(|i| ((i % 5) + 1) as f64 / 512.0)
                .collect();
            floats(dims, &values)
        } else {
            scales(dims)
        }
    };
    let small = |dims: &[i64], seed: usize| {
        let mut t = bytes(dims, seed);
        t.values = t
            .values
            .map(|v| Elements::Int(v.ints().iter().map(|b| b & 0xf3).collect()));
        t
    };
    let seed = 10 * layer;
    let mut inits: Named = vec![
        (
            named("W1"),
            bytes(&[experts, 2 * inter, hidden / 2], 5 + seed),
        ),
        (named("S1"), row_scales(&[experts, 2 * inter, 1])),
        (named("W2"), bytes(&[experts, hidden, inter / 2], 6 + seed)),
        (named("S2"), row_scales(&[experts, hidden, 1])),
    ];
    let mut operands = vec![
        named("X"),
        named("R"),
        named("W1"),
        named("S1"),
        String::new(),
        named("W2"),
        named("S2"),
        String::new(),
    ];
    if bias {
        let scaled = |n: usize, by: f64| -> Vec<f64> { halves(n).iter().map(|v| v / by).collect() };
        let b1 = scaled(count(&[experts, 2 * inter]), (layer + 1) as f64);
        let b2 = scaled(count(&[experts, hidden]), (layer + 2) as f64);
        inits.push((named("B1"), floats(&[experts, 2 * inter], &b1)));
        inits.push((named("B2"), floats(&[experts, hidden], &b2)));
        operands[4] = named("B1");
        operands[7] = named("B2");
    }
    if zeros {
        inits.push((named("Z1"), small(&[experts, 2 * inter, 1], 7 + seed)));
        inits.push((named("Z2"), small(&[experts, hidden, 1], 8 + seed)));
        operands.extend([
            String::new(),
            String::new(),
            String::new(),
            named("Z1"),
            named("Z2"),
        ]);
    }
    let x: Vec<f64> = halves(count(&[tokens, hidden]))
        .iter()
        .map(|v| if zeros { v.abs() + 0.5 } else { *v })
        .collect();
    let mut node_attrs: Vec<(&str, Attr)> = vec![
        ("k", i(2)),
        ("activation_type", s("swiglu")),
        ("swiglu_fusion", i(1)),
        ("activation_alpha", f(1.702)),
        ("activation_beta", f(1.0)),
        ("swiglu_limit", f(7.0)),
        ("normalize_routing_weights", i(1)),
        ("expert_weight_bits", i(4)),
        ("block_size", i(32)),
    ];
    for (name, value) in attrs {
        match node_attrs.iter_mut().find(|(n, _)| n == name) {
            Some((_, slot)) => *slot = value.clone(),
            None => node_attrs.push((name, value.clone())),
        }
    }
    let operands: Vec<&str> = operands.iter().map(String::as_str).collect();
    let mut spec = Spec::new(
        &[],
        vec![node(
            "com.microsoft.QMoE",
            &operands,
            &[&named("Y")],
            &node_attrs,
        )],
    )
    .microsoft();
    spec.inputs = vec![
        (named("X"), floats(&[tokens, hidden], &x)),
        (named("R"), floats(&[tokens, experts], &logits)),
    ];
    spec.inits = inits;
    spec
}

/// Two `QMoE` layers of one layout, the second over the first's output: a model
/// whose layers share pools, which hold as few experts as a budget sets.
fn qmoe_layers(tokens: i64) -> Spec {
    let (first, second) = (
        qmoe(tokens, false, true, &[], 0),
        qmoe(tokens, false, true, &[], 1),
    );
    let input = |s: &Spec, n: &str| {
        s.inputs
            .iter()
            .find(|(i, _)| i == n)
            .expect("a QMoE case feeds its router")
            .clone()
    };
    let mut a = first.nodes[0].clone();
    a.outputs = vec!["H".to_string()];
    let mut b = second.nodes[0].clone();
    b.inputs = b
        .inputs
        .iter()
        .map(|n| {
            if n == "X_1" {
                "H".to_string()
            } else {
                n.clone()
            }
        })
        .collect();
    b.outputs = vec!["Y".to_string()];
    let mut inits = first.inits.clone();
    inits.extend(second.inits.iter().cloned());
    Spec {
        inputs: vec![
            input(&first, "X"),
            input(&first, "R"),
            input(&second, "R_1"),
        ],
        inits,
        nodes: vec![a, b],
        ..first
    }
}

/// A tensor's dims and its elements, as an exact definition writes them.
struct Values {
    dims: Vec<i64>,
    data: Elements,
}

/// A tensor's dims and its elements as reals, which `QMoE`'s definition computes
/// in.
struct Reals {
    dims: Vec<i64>,
    data: Vec<f64>,
}

/// `Mod` with `fmod = 0` over the f32s `A` and `B` of one shape, which only
/// opset 28 defines for floats: "the output is calculated as
/// `A - floor(A / B) * B`. The result has the same sign as `B`." That is C's
/// `fmod`, which Rust's `%` computes exactly, plus `B` where the two signs
/// differ, rounded once. A zero takes `B`'s sign: "If `x` is `±0` and `y` is
/// nonzero, `±0` with the sign of `y` is returned."
fn floor_mod_exact(_: &Spec, given: &Named) -> Values {
    let (dims, [a, b]) = paired(given);
    let data = a
        .floats()
        .iter()
        .zip(b.floats())
        .map(|(&x, &y)| {
            let [x, y] = [x as f32, y as f32];
            let r = x % y;
            let floored = if r == 0.0 {
                0.0_f32.copysign(y)
            } else if (r < 0.0 && y > 0.0) || (r > 0.0 && y < 0.0) {
                r + y
            } else {
                r
            };
            f64::from(floored)
        })
        .collect();
    Values {
        dims,
        data: Elements::Float(data),
    }
}

/// The dims of the operands `A` and `B` `given` names, which share them, and
/// their elements.
fn paired(given: &Named) -> (Vec<i64>, [&Elements; 2]) {
    let [(a, x), (b, y)] = [operand(given, "A"), operand(given, "B")];
    assert_eq!(a.dims, b.dims, "the case broadcasts nothing");
    (a.dims.clone(), [x, y])
}

/// The operand `name`, which `given` holds, and its elements.
fn operand<'a>(given: &'a Named, name: &str) -> (&'a T, &'a Elements) {
    let (_, t) = given
        .iter()
        .find(|(n, _)| n == name)
        .expect("the case feeds the operand");
    (t, t.values.as_ref().expect("the operand is valued"))
}

/// `BitShift` at opset 28, which onnxruntime does not run, over `A` and `B`
/// cast to the type the case shifts in and the result cast back to int64. "For
/// a signed T the right shift is an arithmetic shift (sign-extending)", and "If
/// Y is negative, or is greater than or equal to the number of bits of T, then
/// the result is whatever the sign bit extension alone produces: -1 for a right
/// shift on a negative X, where the fill is a sign bit of 1, and 0 in every
/// other case."
fn shift_exact(c: &Spec, given: &Named) -> Values {
    let shift = c
        .nodes
        .iter()
        .find(|n| n.op == "BitShift")
        .expect("the case shifts");
    let Some(Attr::Str(direction)) = shift.attr("direction") else {
        panic!("direction is a string")
    };
    let cast = c
        .nodes
        .iter()
        .find(|n| n.op == "Cast" && n.outputs[0] == shift.inputs[0])
        .expect("the case casts X to the type it shifts");
    let Some(&Attr::Int(ty)) = cast.attr("to") else {
        panic!("to is an int")
    };
    // Each value as the cast to the shifted type leaves it.
    let wrap = |v: i64| match ty as i32 {
        UINT8 => i64::from(v as u8),
        INT32 => i64::from(v as i32),
        INT64 => v,
        other => panic!("no shift of element type {other}"),
    };
    let bits = match ty as i32 {
        UINT8 => 8,
        INT32 => 32,
        _ => 64,
    };
    let (dims, [a, b]) = paired(given);
    let data = a
        .ints()
        .iter()
        .zip(b.ints())
        .map(|(&x, &y)| {
            let [x, y] = [wrap(x), wrap(y)];
            if !(0..bits).contains(&y) {
                if direction == "RIGHT" && x < 0 { -1 } else { 0 }
            } else if direction == "LEFT" {
                wrap(x << y)
            } else {
                x >> y
            }
        })
        .collect();
    Values {
        dims,
        data: Elements::Int(data),
    }
}

/// The operand `A` a case feeds, and its elements.
fn only_operand(given: &Named) -> (&T, &Elements) {
    operand(given, "A")
}

/// `Expm1`, "`exp(x) - 1` element-wise", or `Log1p`, "`ln(1 + x)`", which
/// onnxruntime does not run, from the f32 each element is fed as. A second node
/// divides each result by its element.
fn near_zero_exact(c: &Spec, given: &Named) -> Values {
    let function = match c.nodes[0].op.as_str() {
        "Expm1" => f64::exp_m1,
        "Log1p" => f64::ln_1p,
        other => panic!("{other} is neither Expm1 nor Log1p"),
    };
    let divided = c.nodes.len() == 2;
    let (a, values) = only_operand(given);
    let data = values
        .floats()
        .iter()
        .map(|v| {
            let x = f64::from(*v as f32);
            if divided {
                function(x) / x
            } else {
                function(x)
            }
        })
        .collect();
    Values {
        dims: a.dims.clone(),
        data: Elements::Float(data),
    }
}

/// `GroupNormalization` of the halves `A` in two groups, scaled by `C` and
/// shifted by `B`. The first stage "finally casts the normalized results back to
/// the original type of `X`", and the second computes in that type.
/// onnxruntime drops that cast on the way to the second.
fn half_group_normalization_exact(_: &Spec, given: &Named) -> Values {
    let half = |v: f64| f64::from(f16::from_f64(v));
    let (a, values) = operand(given, "A");
    let [scale, bias] = ["C", "B"].map(|name| operand(given, name).1.floats());
    let [batch, channels, length] = a.dims[..] else {
        panic!("A has three axes")
    };
    let group = (channels / 2 * length) as usize;
    let mut data = Vec::new();
    for (g, x) in values.floats().chunks(group).enumerate() {
        let n = group as f64;
        let mean = x.iter().sum::<f64>() / n;
        let variance = x.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n;
        for (at, v) in x.iter().enumerate() {
            let channel = g % 2 * (channels as usize / 2) + at / length as usize;
            let normalized = half((v - mean) / (variance + 1e-5).sqrt());
            data.push(half(half(normalized * scale[channel]) + bias[channel]));
        }
    }
    assert_eq!(data.len(), (batch * channels * length) as usize);
    Values {
        dims: a.dims.clone(),
        data: Elements::Float(data),
    }
}

/// `SpaceToDepth` of `A` by blocks of 2 in `CRD` mode, "column-row-depth",
/// which onnxruntime does not run. Its inverse `DepthToSpace` moves the element
/// at channel `4 c + 2 row + column` of `[h, w]` to channel `c` of
/// `[2 h + row, 2 w + column]`.
fn space_to_depth_exact(_: &Spec, given: &Named) -> Values {
    let (a, values) = only_operand(given);
    let [n, channels, rows, columns] = a.dims[..] else {
        panic!("A has four axes")
    };
    let x = values.floats();
    let dims = vec![n, channels * 4, rows / 2, columns / 2];
    let mut data = Vec::with_capacity(x.len());
    for b in 0..n {
        for depth in 0..dims[1] {
            let (c, row, column) = (depth / 4, depth / 2 % 2, depth % 2);
            for h in 0..dims[2] {
                for w in 0..dims[3] {
                    let at = ((b * channels + c) * rows + 2 * h + row) * columns + 2 * w + column;
                    data.push(x[at as usize]);
                }
            }
        }
    }
    Values {
        dims,
        data: Elements::Float(data),
    }
}

/// `ReduceProd` along axis 0 of the int64 matrix `A`, keeping it: each column's
/// product, exactly.
fn column_product_exact(_: &Spec, given: &Named) -> Values {
    let (a, values) = only_operand(given);
    let [rows, columns] = a.dims[..] else {
        panic!("A is a matrix")
    };
    let data = values.ints();
    let products = (0..columns)
        .map(|j| {
            (0..rows)
                .map(|r| data[(r * columns + j) as usize])
                .try_fold(1i64, i64::checked_mul)
                .expect("each product fits an i64")
        })
        .collect();
    Values {
        dims: vec![1, columns],
        data: Elements::Int(products),
    }
}

/// The `QMoE` nodes of case `c` computed from their definition in f64, in order,
/// each over the tensors `given` names and those the nodes before it wrote.
fn qmoe_exact(c: &Spec, given: &Named) -> Values {
    let mut known: Vec<(String, Reals)> = given
        .iter()
        .map(|(n, t)| {
            (
                n.clone(),
                Reals {
                    dims: t.dims.clone(),
                    data: t.values.as_ref().expect("every operand is valued").reals(),
                },
            )
        })
        .collect();
    let mut y = None;
    for n in &c.nodes {
        let out = qmoe_of(n, &known);
        known.push((
            n.outputs[0].clone(),
            Reals {
                dims: out.dims.clone(),
                data: out.data.clone(),
            },
        ));
        y = Some(out);
    }
    let y = y.expect("a QMoE case holds a node");
    Values {
        dims: y.dims,
        data: Elements::Float(y.data),
    }
}

/// The `QMoE` node `n` from its definition: each token's `k` largest logits pick
/// its experts, and each pick weighs its expert's output by its softmax over
/// every expert, divided by the picks' sum where `normalize_routing_weights` is
/// set. Each expert is a `SwiGLU` of interleaved gate and up rows between two
/// products of weights packed in blocks.
fn qmoe_of(n: &Node, given: &[(String, Reals)]) -> Reals {
    let operand = |i: usize| -> Option<&Reals> {
        let name = n.inputs.get(i).filter(|name| !name.is_empty())?;
        Some(
            &given
                .iter()
                .rev()
                .find(|(g, _)| g == name)
                .expect("an operand must be known")
                .1,
        )
    };
    let int = |name: &str| match n.attr(name) {
        Some(Attr::Int(v)) => *v,
        _ => panic!("QMoE must state {name}"),
    };
    let number = |name: &str, fallback: f64| match n.attr(name) {
        Some(Attr::Float(v)) => *v,
        None => fallback,
        Some(_) => panic!("QMoE's {name} must be a float"),
    };
    let (x, router) = (
        operand(0).expect("QMoE reads X"),
        operand(1).expect("QMoE reads the router"),
    );
    let (bits, block, k) = (
        int("expert_weight_bits") as usize,
        int("block_size") as usize,
        int("k") as usize,
    );
    let (alpha, beta) = (
        number("activation_alpha", f64::NAN),
        number("activation_beta", f64::NAN),
    );
    let limit = number("swiglu_limit", f64::INFINITY);
    let hidden = *x.dims.last().expect("X has a hidden axis") as usize;
    let experts = *router.dims.last().expect("the router has an expert axis") as usize;
    let tokens = x.data.len() / hidden;
    let (per, mask) = (8 / bits, (1usize << bits) - 1);
    let packed_at = |values: &[f64], at: usize, i: usize| {
        ((values[at + i / per] as usize) >> ((i % per) * bits)) & mask
    };
    // `rows` rows of expert `e`'s weight at `w`, each `width` values, by `input`.
    let product = |w: usize, rows: usize, width: usize, e: usize, input: &[f64]| -> Vec<f64> {
        let weight = operand(w).expect("QMoE reads its weights");
        let scale = operand(w + 1).expect("QMoE reads its scales");
        let bias = operand(w + 2);
        let zeros = operand(if w == 2 { 11 } else { 12 });
        let blocks = width.div_ceil(block);
        let zero_bytes = blocks.div_ceil(per);
        (0..rows)
            .map(|n| {
                let row = e * rows + n;
                let mut sum = 0.0;
                for (i, v) in input.iter().enumerate().take(width) {
                    let b = i / block;
                    let zero =
                        zeros.map_or(1 << (bits - 1), |z| packed_at(&z.data, row * zero_bytes, b));
                    let q = packed_at(&weight.data, row * (width / per), i);
                    sum += v * (q as f64 - zero as f64) * scale.data[row * blocks + b];
                }
                sum + bias.map_or(0.0, |b| b.data[row])
            })
            .collect()
    };
    let inner = operand(2).expect("QMoE reads its first weights").dims[1] as usize / 2;
    let normalize = int("normalize_routing_weights") != 0;
    let mut data = Vec::new();
    for t in 0..tokens {
        let logits = &router.data[t * experts..(t + 1) * experts];
        let mut picks: Vec<usize> = (0..experts).collect();
        picks.sort_by(|&a, &b| logits[b].total_cmp(&logits[a]).then(a.cmp(&b)));
        picks.truncate(k);
        let top = logits.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let p: Vec<f64> = logits.iter().map(|l| (l - top).exp()).collect();
        let total: f64 = if normalize {
            picks.iter().map(|&e| p[e]).sum()
        } else {
            p.iter().sum()
        };
        let row = &x.data[t * hidden..(t + 1) * hidden];
        let mut y = vec![0.0; hidden];
        for &e in &picks {
            let h = product(2, 2 * inner, hidden, e, row);
            let a: Vec<f64> = (0..inner)
                .map(|i| {
                    let g = h[2 * i].min(limit);
                    let u = h[2 * i + 1].min(limit).max(-limit);
                    (g / (1.0 + (-alpha * g).exp())) * (u + beta)
                })
                .collect();
            for (n, v) in product(5, hidden, inner, e, &a).into_iter().enumerate() {
                y[n] += (p[e] / total) * v;
            }
        }
        data.extend(y);
    }
    Reals {
        dims: x.dims.clone(),
        data,
    }
}

/// `gathered` of a table of 5 rows of `width` values of 4 bits in blocks of
/// `block`.
fn gather_blocks(width: i64, block: i64, zeros: bool, attrs: &[(&str, Attr)]) -> Spec {
    let blocks = (width + block - 1) / block;
    let packed = [5, (blocks + 1) / 2];
    let zeros: &[i64] = if zeros { &packed } else { &[] };
    gathered(&[5, width / 2], [4, block], &[5, blocks], zeros, attrs)
}

/// The case `c` with its one node's attributes `names` left out, so the run
/// takes their defaults.
fn without(mut c: Spec, names: &[&str]) -> Spec {
    let [only] = c.nodes.as_mut_slice() else {
        panic!("a case without attributes must hold one node")
    };
    only.attrs.retain(|(n, _)| !names.contains(&n.as_str()));
    c
}

/// The cases of operators of one kind, which one test file of each backend runs.
/// The memory a file takes to compile grows faster than its cases do: 2 GiB at
/// 150 of them, and 4 at 300. So a family holds `MOST` at the most. That is for
/// a case of a few nodes. An operator whose body is hundreds of them needs a
/// family of far fewer cases: 22 of `packed_indexer` take 9 GiB. `wado test`
/// prints the peak of a file.
struct Family {
    name: &'static str,
    cases: Vec<(String, Spec)>,
}

impl Family {
    const MOST: usize = 150;

    fn new(name: &'static str, write: impl Fn(&mut dyn FnMut(&str, Spec))) -> Family {
        let mut cases = Vec::new();
        write(&mut |name, spec| cases.push((name.to_string(), spec)));
        assert!(
            cases.len() <= Family::MOST,
            "{name}: {} cases are more than one test file compiles, so split it",
            cases.len()
        );
        Family { name, cases }
    }
}

fn families() -> Vec<Family> {
    vec![
        Family::new("algebra", |mut add| algebra::cases(&mut add)),
        Family::new("arithmetic", |mut add| {
            arithmetic(&mut add);
            activations(&mut add);
        }),
        Family::new("attention", |mut add| {
            attention::cases(&mut add);
            contrib_attention::cases(&mut add);
        }),
        Family::new("block_product", |mut add| {
            block_product::cases(&mut add);
            experts::cases(&mut add);
        }),
        Family::new("classical", |mut add| classical::cases(&mut add)),
        Family::new("contrib", |mut add| contrib::cases(&mut add)),
        Family::new("core", |mut add| core(&mut add)),
        Family::new("gate", |mut add| {
            gate::cases(&mut add);
            fused_activation::cases(&mut add);
            low_rank::cases(&mut add);
        }),
        Family::new("image", |mut add| {
            image::cases(&mut add);
            region::cases(&mut add);
        }),
        Family::new("integer", |mut add| integer::cases(&mut add)),
        Family::new("kept", |mut add| kept::cases(&mut add)),
        Family::new("language", |mut add| {
            language(&mut add);
            group_attention::cases(&mut add);
        }),
        Family::new("layout", |mut add| {
            layouts(&mut add);
            layout::cases(&mut add);
            indexing::cases(&mut add);
        }),
        Family::new("linear_attention", |mut add| {
            linear_attention::cases(&mut add);
            state_space::cases(&mut add);
        }),
        Family::new("logic", |mut add| logic(&mut add)),
        Family::new("loops", |mut add| loops::cases(&mut add)),
        Family::new("searches", |mut add| searches::cases(&mut add)),
        Family::new("normalization", |mut add| {
            layer_normalizations(&mut add);
            channel_normalizations(&mut add);
            normalization::cases(&mut add);
        }),
        Family::new("packed", |mut add| packed::cases(&mut add)),
        Family::new("packed_indexer", |mut add| packed_indexer::cases(&mut add)),
        Family::new("packed_weight", |mut add| packed_weight::cases(&mut add)),
        Family::new("paged_attention", |mut add| {
            paged_attention::cases(&mut add);
        }),
        Family::new("quantization", |mut add| {
            quantization::cases(&mut add);
            contrib_quantization::cases(&mut add);
        }),
        Family::new("moved_texts", |mut add| moved_texts::cases(&mut add)),
        Family::new("recurrence", |mut add| recurrence::cases(&mut add)),
        Family::new("reduction", |mut add| {
            reductions(&mut add);
            reduction::cases(&mut add);
        }),
        Family::new("sequences", |mut add| sequences::cases(&mut add)),
        Family::new("signal", |mut add| signal::cases(&mut add)),
        Family::new("sparse_attention", |mut add| {
            sparse_attention::cases(&mut add);
        }),
        Family::new("support_vector", |mut add| support_vector::cases(&mut add)),
        Family::new("texts", |mut add| texts::cases(&mut add)),
        Family::new("tokens", |mut add| tokens::cases(&mut add)),
        Family::new("tree", |mut add| tree::cases(&mut add)),
        Family::new("window", |mut add| window::cases(&mut add)),
    ]
}

#[allow(clippy::too_many_lines)]
fn arithmetic(add: &mut impl FnMut(&str, Spec)) {
    add("AddSame", binary("Add", &[2, 3], &[2, 3]));
    add("AddSuffix", binary("Add", &[2, 3], &[3]));
    add("AddPrefix", binary("Add", &[3], &[2, 3]));
    add("MulStretchRight", binary("Mul", &[2, 3], &[2, 1]));
    add("SubStretchLeft", binary("Sub", &[1, 3], &[2, 3]));
    add("AddStretchBoth", binary("Add", &[2, 1], &[1, 3]));
    add("MulStretchLeftLast", binary("Mul", &[2, 1], &[2, 3]));
    add("SubStretchRanks", binary("Sub", &[3, 1, 4], &[2, 4]));
    add(
        "DivByZero",
        Spec::new(
            &[
                ("A", floats(&[2, 3], &[1.0, -1.0, 0.0, 3.0, -3.0, 0.5])),
                ("B", floats(&[2, 3], &[0.0, 0.0, 0.0, 2.0, -0.5, 4.0])),
            ],
            one("Div", &["A", "B"], &[]),
        ),
    );
    // Every pairing of signs, a zero dividend and an exact quotient.
    let modulo = |a: T, b: T, fmod: i64| {
        let ty = a.ty;
        Spec::new(
            &[("A", a), ("B", b)],
            one("Mod", &["A", "B"], &[("fmod", i(fmod))]),
        )
        .out(ty)
    };
    let float_modulo = |a: &[f64], b: &[f64], fmod: i64| {
        let dims = [a.len() as i64];
        modulo(floats(&dims, a), floats(&dims, b), fmod)
    };
    let dividends = [7, -7, 7, -7, 0, 6, -6, 9];
    let divisors = [3, 3, -3, -3, 4, -2, 2, -9];
    let int_modulo = |fmod: i64| modulo(int64(&[8], &dividends), int64(&[8], &divisors), fmod);
    add("ModFloorInts", int_modulo(0));
    add("ModTruncInts", int_modulo(1));
    // A quotient past f32's integers, the infinities, NaN and the zeros.
    add(
        "ModTruncFloats",
        float_modulo(
            &[
                5.5,
                -5.5,
                5.5,
                -5.5,
                -0.0,
                3.0,
                1.0e9,
                f64::INFINITY,
                f64::NAN,
                2.0,
                2.0,
            ],
            &[
                2.0,
                2.0,
                -2.0,
                -2.0,
                2.0,
                f64::NEG_INFINITY,
                0.3,
                2.0,
                2.0,
                0.0,
                f64::NAN,
            ],
            1,
        ),
    );
    add(
        "ModFloorFloats",
        float_modulo(
            &[
                5.5,
                -5.5,
                5.5,
                -5.5,
                0.0,
                -0.0,
                4.0,
                -4.0,
                3.0,
                -3.0,
                1.0e9,
                f64::INFINITY,
                2.0,
            ],
            &[
                2.0,
                2.0,
                -2.0,
                -2.0,
                -2.0,
                2.0,
                2.0,
                -2.0,
                f64::INFINITY,
                f64::INFINITY,
                -0.3,
                2.0,
                0.0,
            ],
            0,
        )
        .opset(28)
        .exact(floor_mod_exact),
    );
    add("PowTensor", binary("Pow", &[2, 3], &[2, 3]));
    add(
        "PowHalf",
        Spec::new(&[("A", float(&[2, 3]))], one("Pow", &["A", "E"], &[]))
            .inits(&[("E", floats(&[], &[0.5]))]),
    );
    add(
        "SubFromScalar",
        Spec::new(&[("A", float(&[2, 3]))], one("Sub", &["E", "A"], &[]))
            .inits(&[("E", floats(&[], &[1.5]))]),
    );

    // `halves` holds -2.5, 0.5 and 1.5, ties a rounding sends to the even
    // neighbour.
    for op in [
        "Relu", "Sigmoid", "Tanh", "Erf", "Exp", "Log", "Sqrt", "Neg", "Abs", "Identity", "Floor",
        "Ceil", "Round", "Sin", "Cos", "Tan", "Atan", "Sinh", "Cosh", "Asinh",
    ] {
        add(op, unary(op, &[]));
    }
    let edges = |op: &str, values: &[f64]| {
        Spec::new(
            &[("A", floats(&[values.len() as i64], values))],
            one(op, &["A"], &[]),
        )
    };
    // A rounding keeps the sign of a zero, NaN and the infinities, and an f32
    // past 2^23, which is already whole.
    let rounded = [
        f64::NAN,
        -0.0,
        -0.5,
        0.5,
        -3.5,
        f64::INFINITY,
        f64::NEG_INFINITY,
        8_388_609.0,
    ];
    for op in ["Floor", "Ceil", "Round"] {
        add(&format!("{op}Edges"), edges(op, &rounded));
    }
    // Within [-1, 1], its ends included, and outside, where each is NaN.
    let bounded = [-1.0, -0.75, -0.1, 0.0, 0.6, 1.0, 1.5];
    for op in ["Asin", "Acos", "Atanh"] {
        add(&format!("{op}Bounded"), edges(op, &bounded));
    }
    add(
        "AcoshAboveOne",
        edges("Acosh", &[1.0, 1.5, 3.0, 10.0, 100.0, 0.5]),
    );

    // Inference copies the data at every opset, a mask of all ones beside it.
    add("Dropout", unary("Dropout", &[]));
    add(
        "DropoutNotTraining",
        Spec::new(
            &[("A", float(&[2, 3]))],
            one("Dropout", &["A", "R", "T"], &[]),
        )
        .inits(&[("R", floats(&[], &[0.5])), ("T", integers(BOOL, &[], &[0]))]),
    );
    // Before opset 12 the specification leaves the mask's elements open, and
    // before opset 10 it is of the data's type.
    for (name, opset) in [("DropoutMask", 13), ("DropoutMaskBefore12", 10)] {
        add(
            name,
            Spec::new(
                &[("A", float(&[2, 3]))],
                vec![
                    node("Dropout", &["A"], &["D", "M"], &[]),
                    node("Cast", &["M"], &["Y"], &[to(FLOAT)]),
                ],
            )
            .opset(opset),
        );
    }
    add(
        "DropoutMaskBefore10",
        Spec::new(
            &[("A", float(&[2, 3]))],
            vec![node("Dropout", &["A"], &["D", "Y"], &[])],
        )
        .opset(7),
    );
    add(
        "DropoutRatio",
        unary("Dropout", &[("ratio", f(0.3))]).opset(7),
    );

    let size = |dims: &[i64]| Spec::new(&[("A", float(dims))], one("Size", &["A"], &[])).out(INT64);
    add("Size", size(&[2, 3, 4]));
    add("SizeOfScalar", size(&[]));
    add("SizeOfEmpty", size(&[2, 0]));

    add("Max", binary("Max", &[2, 3], &[3]));
    add("Min", binary("Min", &[2, 3], &[2, 1]));
    add("MaxOfThree", of_three("Max"));
    add("MinOfOne", unary("Min", &[]));

    add(
        "Clip",
        clip(
            &[("L", floats(&[], &[-1.0])), ("H", floats(&[], &[1.5]))],
            &["L", "H"],
        ),
    );
    add("ClipBelow", clip(&[("L", floats(&[], &[-1.0]))], &["L"]));
    add("ClipAbove", clip(&[("H", floats(&[], &[1.5]))], &["", "H"]));
    add("ClipUnbounded", clip(&[], &[]));
    add(
        "ClipByAttributes",
        Spec::new(
            &[("A", float(&[2, 3]))],
            one("Clip", &["A"], &[("min", f(-1.0)), ("max", f(1.5))]),
        )
        .opset(6),
    );
    // Before opset 11 an absent bound is the float's greatest magnitude, so an
    // infinity is clipped to it.
    add(
        "ClipByDefaultAttributes",
        Spec::new(
            &[(
                "A",
                floats(
                    &[2, 3],
                    &[f64::NEG_INFINITY, -1.0, 0.0, 1.5, 3.0e38, f64::INFINITY],
                ),
            )],
            one("Clip", &["A"], &[]),
        )
        .opset(6),
    );
    add(
        "ClipCrossed",
        clip(
            &[("L", floats(&[], &[2.0])), ("H", floats(&[], &[-1.0]))],
            &["L", "H"],
        ),
    );
}

/// The operators Loam computes with an operation of its own, and those that
/// come to one.
#[allow(clippy::too_many_lines)]
fn core(add: &mut impl FnMut(&str, Spec)) {
    add("MatMul", binary("MatMul", &[2, 3], &[3, 4]));
    add("MatMulBatched", binary("MatMul", &[2, 2, 3], &[2, 3, 4]));
    add("MatMulShared", binary("MatMul", &[2, 2, 3], &[3, 4]));
    add("MatMulRowVector", binary("MatMul", &[3], &[3, 4]));
    add("MatMulColumnVector", binary("MatMul", &[2, 3], &[3]));
    add(
        "MatMulBroadcastBatch",
        binary("MatMul", &[1, 2, 3], &[2, 3, 4]),
    );
    // A language model's head: the product by a weight's transpose, which Loam
    // reads as the weight is stored, with an operator after it to join.
    let weight: Vec<f64> = halves(30).iter().map(|v| v - 0.3).collect();
    add(
        "MatMulTransposedWeight",
        Spec::new(
            &[("A", float(&[2, 2, 5]))],
            vec![
                node("Transpose", &["E"], &["T"], &[]),
                node("MatMul", &["A", "T"], &["P"], &[]),
                node("Relu", &["P"], &["Y"], &[]),
            ],
        )
        .inits(&[("E", floats(&[6, 5], &weight))]),
    );

    add(
        "Gemm",
        Spec::new(
            &[
                ("A", float(&[2, 3])),
                ("B", float(&[3, 4])),
                ("C", float(&[4])),
            ],
            one("Gemm", &["A", "B", "C"], &[]),
        ),
    );
    add(
        "GemmTransposedScaled",
        Spec::new(
            &[
                ("A", float(&[3, 2])),
                ("B", float(&[4, 3])),
                ("C", float(&[1, 4])),
            ],
            one(
                "Gemm",
                &["A", "B", "C"],
                &[
                    ("alpha", f(0.5)),
                    ("beta", f(2.0)),
                    ("transA", i(1)),
                    ("transB", i(1)),
                ],
            ),
        ),
    );
    add(
        "GemmHalfScaled",
        half_gemm(100.0, 100.0, None, &[("alpha", f(1e-8))]),
    );
    add(
        "GemmHalfScaledBack",
        half_gemm(256.0, 256.0, None, &[("alpha", f(0.5))]),
    );
    add(
        "GemmHalfBiasedBack",
        half_gemm(256.0, 256.0, Some(-32768.0), &[]),
    );
    add(
        "GemmHalfBiasScaled",
        half_gemm(
            1.0,
            1.0,
            Some(60000.0),
            &[("beta", f(2.0)), ("alpha", f(-65000.0))],
        ),
    );
    add(
        "GemmScalarBias",
        Spec::new(
            &[
                ("A", float(&[2, 3])),
                ("B", float(&[3, 4])),
                ("C", float(&[])),
            ],
            one("Gemm", &["A", "B", "C"], &[]),
        ),
    );

    add(
        "TransposeReversed",
        Spec::new(&[("A", float(&[2, 3, 4]))], one("Transpose", &["A"], &[])),
    );
    add(
        "TransposeSwap",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one("Transpose", &["A"], &[("perm", ints(&[1, 0, 2]))]),
        ),
    );
    add(
        "TransposeCycle",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one("Transpose", &["A"], &[("perm", ints(&[2, 0, 1]))]),
        ),
    );

    add(
        "ReshapeKeepRest",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one("Reshape", &["A", "S"], &[]),
        )
        .inits(&[("S", int64(&[2], &[0, -1]))]),
    );
    add(
        "ReshapeSplit",
        Spec::new(&[("A", float(&[2, 12]))], one("Reshape", &["A", "S"], &[]))
            .inits(&[("S", int64(&[3], &[2, 3, 4]))]),
    );
    add(
        "FlattenAll",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one("Flatten", &["A"], &[("axis", i(0))]),
        ),
    );
    add(
        "FlattenLast",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one("Flatten", &["A"], &[("axis", i(-1))]),
        ),
    );
    add(
        "UnsqueezeEnds",
        Spec::new(&[("A", float(&[2, 3]))], one("Unsqueeze", &["A", "X"], &[]))
            .inits(&[("X", int64(&[2], &[-1, 0]))]),
    );
    add(
        "SqueezeAll",
        Spec::new(&[("A", float(&[1, 3, 1]))], one("Squeeze", &["A"], &[])),
    );
    add(
        "SqueezeLast",
        Spec::new(
            &[("A", float(&[1, 3, 1]))],
            one("Squeeze", &["A", "X"], &[]),
        )
        .inits(&[("X", int64(&[1], &[-1]))]),
    );

    add(
        "SplitEqual",
        Spec::new(
            &[("A", float(&[2, 6]))],
            vec![node("Split", &["A"], &["Y", "P", "Q"], &[("axis", i(1))])],
        ),
    );
    add(
        "SplitSizes",
        Spec::new(
            &[("A", float(&[2, 7]))],
            vec![node("Split", &["A", "S"], &["P", "Y"], &[("axis", i(-1))])],
        )
        .inits(&[("S", int64(&[2], &[2, 5]))]),
    );

    add(
        "Conv",
        Spec::new(
            &[
                ("A", float(&[1, 2, 4, 4])),
                ("W", float(&[3, 2, 3, 3])),
                ("B", float(&[3])),
            ],
            one("Conv", &["A", "W", "B"], &[("pads", ints(&[1, 1, 1, 1]))]),
        ),
    );
    add(
        "ConvStridedDilated",
        Spec::new(
            &[("A", float(&[1, 2, 7, 7])), ("W", float(&[3, 2, 2, 2]))],
            one(
                "Conv",
                &["A", "W"],
                &[("strides", ints(&[2, 2])), ("dilations", ints(&[2, 2]))],
            ),
        ),
    );
    add(
        "ConvSameLower",
        Spec::new(
            &[("A", float(&[1, 2, 4, 4])), ("W", float(&[3, 2, 2, 2]))],
            one("Conv", &["A", "W"], &[("auto_pad", s("SAME_LOWER"))]),
        ),
    );
    add(
        "Conv1D",
        Spec::new(
            &[("A", float(&[1, 1, 6])), ("W", float(&[2, 1, 3]))],
            one("Conv", &["A", "W"], &[]),
        ),
    );
    add(
        "ConvGrouped",
        Spec::new(
            &[("A", float(&[1, 4, 3, 3])), ("W", float(&[2, 2, 2, 2]))],
            one("Conv", &["A", "W"], &[("group", i(2))]),
        ),
    );
    // The bias is added to a result past a half's range.
    add(
        "ConvHalfBiased",
        over_halves(
            Spec::new(
                &[
                    ("A", floats(&[1, 1, 1, 2], &[256.0, 1.0])),
                    ("W", floats(&[1, 1, 1, 1], &[256.0])),
                    ("B", floats(&[1], &[-32768.0])),
                ],
                one("Conv", &["A", "W", "B"], &[]),
            ),
            &["A", "W", "B"],
        ),
    );
    add(
        "ConvDepthwise",
        Spec::new(
            &[
                ("A", float(&[1, 3, 4, 4])),
                ("W", float(&[3, 1, 3, 3])),
                ("B", float(&[3])),
            ],
            one(
                "Conv",
                &["A", "W", "B"],
                &[("group", i(3)), ("pads", ints(&[1, 1, 1, 1]))],
            ),
        ),
    );

    add("SoftmaxLast", unary("Softmax", &[]));
    add(
        "SoftmaxFirst",
        Spec::new(
            &[("A", float(&[2, 3]))],
            one("Softmax", &["A"], &[("axis", i(0))]),
        ),
    );
    // Before opset 7, arithmetic with `broadcast` aligned B at A's `axis`, which a
    // B unsqueezed along the axes after it restates.
    let at_axis = |name: &str, op: &str, b: &[i64], axis: i64, after: i64| {
        let mut spec = Spec::new(
            &[("A", float(&[2, 3, 4])), ("B", float(b))],
            one(op, &["A", "B"], &[("broadcast", i(1)), ("axis", i(axis))]),
        )
        .opset(6);
        spec.oracle = Some(Oracle {
            inits: Some(named(&[("S", int64(&[1], &[after]))])),
            nodes: Some(vec![
                node("Unsqueeze", &["B", "S"], &["U"], &[]),
                node(op, &["A", "U"], &["Y"], &[]),
            ]),
            opset: Some(13),
            ..Oracle::default()
        });
        (name.to_string(), spec)
    };
    let (n, c) = at_axis("AddAtAxis", "Add", &[3], 1, 1);
    add(&n, c);
    let (n, c) = at_axis("SubAtLeadingAxes", "Sub", &[2, 3], 0, 2);
    add(&n, c);

    // Before opset 13, Softmax normalized every axis from `axis` on as one lane.
    add(
        "SoftmaxFlattenedDefault",
        Spec::new(&[("A", float(&[2, 3, 4]))], one("Softmax", &["A"], &[])).opset(11),
    );
    add(
        "SoftmaxFlattenedFirst",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one("Softmax", &["A"], &[("axis", i(0))]),
        )
        .opset(11),
    );
    add(
        "SoftmaxMiddle",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one("Softmax", &["A"], &[("axis", i(1))]),
        ),
    );
    add(
        "SoftmaxLarge",
        Spec::new(
            &[(
                "A",
                floats(&[2, 3], &[1000.0, 1001.0, 1002.0, -1000.0, 0.0, 1000.0]),
            )],
            one("Softmax", &["A"], &[]),
        ),
    );

    add(
        "ReduceMeanKept",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one("ReduceMean", &["A"], &[("axes", ints(&[1]))]),
        ),
    );
    add(
        "ReduceMeanDropped",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one(
                "ReduceMean",
                &["A"],
                &[("axes", ints(&[-1])), ("keepdims", i(0))],
            ),
        ),
    );
    add(
        "ReduceMeanAll",
        Spec::new(&[("A", float(&[2, 3, 4]))], one("ReduceMean", &["A"], &[])),
    );
    add(
        "ReduceSumLast",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one("ReduceSum", &["A", "X"], &[]),
        )
        .inits(&[("X", int64(&[1], &[-1]))]),
    );
    add(
        "ReduceSumNoop",
        Spec::new(
            &[("A", float(&[2, 3]))],
            one("ReduceSum", &["A"], &[("noop_with_empty_axes", i(1))]),
        ),
    );
    // Integers sum exactly, where an f32 would round 2^53 + 1 - 7.
    let p53 = 1i64 << 53;
    add(
        "ReduceSumInt64",
        Spec::new(
            &[("A", int64(&[2, 3], &[1, 0, 1, p53, 1, -7]))],
            one("ReduceSum", &["A", "X"], &[]),
        )
        .inits(&[("X", int64(&[1], &[1]))])
        .out(INT64),
    );
    add(
        "SubInt64",
        Spec::new(
            &[("A", int64(&[2, 2], &[5, -3, p53, 0]))],
            one("Sub", &["A", "B"], &[]),
        )
        .inits(&[("B", int64(&[1], &[1]))])
        .out(INT64),
    );

    add(
        "ArgMaxKept",
        Spec::new(
            &[("A", scattered(&[2, 3, 4]))],
            one("ArgMax", &["A"], &[("axis", i(1))]),
        )
        .out(INT64),
    );
    add(
        "ArgMaxDropped",
        Spec::new(
            &[("A", scattered(&[2, 3, 4]))],
            one("ArgMax", &["A"], &[("axis", i(-1)), ("keepdims", i(0))]),
        )
        .out(INT64),
    );
    add(
        "ArgMaxFirst",
        Spec::new(&[("A", scattered(&[3, 2]))], one("ArgMax", &["A"], &[])).out(INT64),
    );
    // Each row's greatest twice, and an infinity: the first of them is the index.
    let inf = f64::INFINITY;
    add(
        "ArgMaxTies",
        Spec::new(
            &[(
                "A",
                floats(
                    &[3, 4],
                    &[
                        1.0, 3.0, 3.0, 0.0, -1.0, -2.0, -1.0, -3.0, -inf, inf, 2.0, inf,
                    ],
                ),
            )],
            one("ArgMax", &["A"], &[("axis", i(1))]),
        )
        .out(INT64),
    );

    // Loam holds no bool at the boundary, so the condition is cast from a float.
    add(
        "WhereBroadcast",
        Spec::new(
            &[
                ("C", floats(&[2, 3], &[1.0, 0.0, -2.0, 0.0, 0.0, 0.5])),
                ("A", float(&[2, 3])),
                ("B", float(&[3])),
            ],
            vec![
                node("Cast", &["C"], &["M"], &[to(BOOL)]),
                node("Where", &["M", "A", "B"], &["Y"], &[]),
            ],
        ),
    );

    add(
        "GatherRows",
        Spec::new(
            &[("A", float(&[4, 3])), ("I", int64(&[2], &[3, -1]))],
            one("Gather", &["A", "I"], &[]),
        ),
    );
    add(
        "GatherScalarIndex",
        Spec::new(&[("A", float(&[4, 3]))], one("Gather", &["A", "I"], &[]))
            .inits(&[("I", int64(&[], &[1]))]),
    );
    add(
        "GatherMatrixIndices",
        Spec::new(
            &[("A", float(&[4, 3])), ("I", int64(&[2, 2], &[0, 1, 3, 2]))],
            one("Gather", &["A", "I"], &[]),
        ),
    );
    add(
        "GatherColumns",
        Spec::new(
            &[("A", float(&[4, 3])), ("I", int64(&[2], &[2, 0]))],
            one("Gather", &["A", "I"], &[("axis", i(1))]),
        ),
    );

    add(
        "SliceBackByTwo",
        Spec::new(
            &[("A", float(&[4, 5]))],
            one("Slice", &["A", "B", "E", "X", "P"], &[]),
        )
        .inits(&[
            ("B", int64(&[1], &[-1])),
            ("E", int64(&[1], &[-10000])),
            ("X", int64(&[1], &[-1])),
            ("P", int64(&[1], &[-2])),
        ]),
    );
    add(
        "SliceTwoAxes",
        Spec::new(
            &[("A", float(&[4, 5]))],
            one("Slice", &["A", "B", "E", "X", "P"], &[]),
        )
        .inits(&[
            ("B", int64(&[2], &[1, 0])),
            ("E", int64(&[2], &[3, 5])),
            ("X", int64(&[2], &[0, 1])),
            ("P", int64(&[2], &[1, 2])),
        ]),
    );

    let odd = [0.0, -0.0, 0.5, -3.5, inf, f64::NAN];
    add("CastToInt64", cast(INT64, None, None));
    add("CastToBool", cast(BOOL, Some(FLOAT), Some(&odd)));
    add("CastBoolToInt64", cast(BOOL, Some(INT64), Some(&odd)));
    add("CastToInt32", cast(INT32, Some(INT64), None));
    // Past a half's range, a tie between two halves, and a value below its least.
    add(
        "CastThroughFloat16",
        cast(
            FLOAT16,
            Some(FLOAT),
            Some(&[0.1, -65520.0, 65519.0, 1.000_488_281_25, 1e-8, -0.0]),
        ),
    );
    add(
        "CastThroughBFloat16",
        cast(
            BFLOAT16,
            Some(FLOAT),
            Some(&[0.1, -65520.0, 3.4e38, 1.003_906_25, 1e-40, -0.0]),
        ),
    );
    // A constant cast at build time rounds as one cast at run does: 0.1 is no half.
    let onto = [0.0, 0.0, 0.0, 0.0, 1.0, 2.0];
    add(
        "CastConstantToFloat16",
        in_half(
            &onto,
            vec![
                node("Cast", &["C"], &["D"], &[to(FLOAT16)]),
                node("Add", &["H", "D"], &["S"], &[]),
            ],
        ),
    );
    // onnxruntime leaves this one unrounded, so the constant holds halves.
    add(
        "CastLikeConstant",
        in_half(
            &onto,
            vec![
                node(
                    "Constant",
                    &[],
                    &["K"],
                    &[("value", f32_tensor("k", &[3], &[0.5, -2.0, 1.5]))],
                ),
                node("CastLike", &["K", "H"], &["D"], &[]),
                node("Add", &["H", "D"], &["S"], &[]),
            ],
        )
        .opset(15),
    );
    // A value the run computes, cast to a half and back as RMSNormalization's body does.
    add(
        "CastLikeComputed",
        in_half(
            &onto,
            vec![
                node("Cast", &["H"], &["W"], &[to(FLOAT)]),
                node("Mul", &["W", "W"], &["Q"], &[]),
                node("CastLike", &["Q", "H"], &["S"], &[]),
            ],
        )
        .opset(15),
    );
    // Where `erf` is 0, 1 or -1 to the last bit of either width.
    add(
        "GeluFloat16",
        in_half(
            &[0.0, 8.0, -8.0, 16.0, -16.0, 32.0],
            vec![node("Gelu", &["H"], &["S"], &[])],
        )
        .opset(20),
    );
    add("GeluHalfErf", half_gelu("none", gelu_tail()));
    add("GeluHalfTanh", half_gelu("tanh", gelu_tail()));
    add("GeluHalfTanhFar", half_gelu("tanh", gelu_far()));
    add(
        "CastFromInt64",
        Spec::new(
            &[(
                "A",
                int64(&[2, 3], &[-3, -1, 0, 1, 2, 9_007_199_254_740_993]),
            )],
            one("Cast", &["A"], &[to(FLOAT)]),
        ),
    );

    add(
        "ConstantOfShape",
        Spec::new(
            &[("A", float(&[2, 3]))],
            vec![
                node("Shape", &["A"], &["S"], &[]),
                node(
                    "ConstantOfShape",
                    &["S"],
                    &["Y"],
                    &[("value", f32_tensor("v", &[1], &[2.5]))],
                ),
            ],
        ),
    );
    // A half constant by its bit patterns: 1.5, -2, the half nearest 0.1, and the
    // smallest subnormal.
    add(
        "ConstantFloat16",
        half_constant(FLOAT16, &[0x3e00, 0xc000, 0x2e66, 0x0001]),
    );
    add(
        "ConstantBFloat16",
        half_constant(BFLOAT16, &[0x3fc0, 0xc000, 0x3dcd, 0x0001]),
    );
    add(
        "ShapeWindow",
        Spec::new(
            &[("A", float(&[2, 3, 4]))],
            one("Shape", &["A"], &[("start", i(1)), ("end", i(-1))]),
        )
        .out(INT64)
        .opset(15),
    );
    add(
        "ConcatShapes",
        Spec::new(
            &[("A", float(&[2, 3])), ("B", float(&[4]))],
            vec![
                node("Shape", &["A"], &["S"], &[]),
                node("Shape", &["B"], &["T"], &[]),
                node("Concat", &["S", "T"], &["Y"], &[("axis", i(0))]),
            ],
        )
        .out(INT64),
    );

    // The operators ONNX defines as functions of others, and one onnxruntime adds to
    // the default domain: an RMS normalization.
    add(
        "SimplifiedLayerNormalization",
        Spec::new(
            &[("A", float(&[2, 4]))],
            one(
                "SimplifiedLayerNormalization",
                &["A", "S"],
                &[("epsilon", f(1e-5)), ("axis", i(-1))],
            ),
        )
        .inits(&[("S", floats(&[4], &[1.0, -0.5, 2.0, 0.25]))])
        .opset(17),
    );
    // onnxruntime documents none of its defaults; values whose mean square is
    // near the `epsilon` show the one the run takes.
    add(
        "SimplifiedLayerNormalizationDefaults",
        Spec::new(
            &[(
                "A",
                floats(&[2, 3], &[1e-6, 2e-6, -1e-6, -2e-6, 3e-6, 1e-6]),
            )],
            one("SimplifiedLayerNormalization", &["A", "S"], &[]),
        )
        .inits(&[("S", floats(&[3], &[1.0, -0.5, 2.0]))])
        .opset(17),
    );
    // The default `stash_type` computes in f32.
    add("SimplifiedLayerNormalizationHalf", half_norm(&["A", "C"]));
    // The output takes the scale's element type, which may differ from the input's.
    add("SimplifiedLayerNormalizationMixed", half_norm(&["C"]));

    add("SkipNorm", skip_norm(None, None, false, 0));
    add("SkipNormBias", skip_norm(None, None, true, 0));
    add("SkipNormMean", skip_norm(None, None, true, 1));
    add("SkipNormInverse", skip_norm(None, None, true, 2));
    add("SkipNormSum", skip_norm(None, None, true, 3));
    // onnxruntime documents no default `epsilon`; values whose mean square is
    // near it show the one the run takes, 1e-12.
    let tiny = [1e-6, 2e-6, -1e-6, -2e-6, 3e-6, 1e-6];
    add(
        "SkipNormDefaultEpsilon",
        without(
            skip_norm(Some(&tiny), Some(&[0.0; 6]), false, 0),
            &["epsilon"],
        ),
    );
    // Sums past a half's range: whether the normalization reads the sum rounded to
    // a half or the one computed in f32.
    let (pa, pb) = (
        [60000.0, 1.0, 2.0, 3.0, -60000.0, 1.0],
        [60000.0, 0.0, 0.0, 0.0, -60000.0, 0.0],
    );
    add(
        "SkipNormHalf",
        over_halves(skip_norm(Some(&pa), Some(&pb), false, 0), &["A", "B", "C"]),
    );
    add(
        "SkipNormHalfSum",
        over_halves(skip_norm(Some(&pa), Some(&pb), false, 3), &["A", "B", "C"]),
    );
    add(
        "GeluTanh",
        Spec::new(
            &[("A", gelu_tail())],
            one("Gelu", &["A"], &[("approximate", s("tanh"))]),
        )
        .opset(20),
    );
    add(
        "GeluErf",
        Spec::new(&[("A", gelu_tail())], one("Gelu", &["A"], &[])).opset(20),
    );

    add("ExpandUnit", expand(&[2, 1], &[2, 3]));
    add("ExpandRank", expand(&[3], &[2, 1, 3]));
    // The target's 1 keeps the operand's extent, since Expand broadcasts both ways.
    add("ExpandBothWays", expand(&[2, 1], &[1, 3]));
}

/// The operators onnxruntime's builder of generative models writes.
#[allow(clippy::too_many_lines)]
fn language(add: &mut impl FnMut(&str, Spec)) {
    let g = |s: i64, past: i64, heads: i64, kv: i64| Gqa {
        s,
        past,
        heads,
        kv,
        dim: 16,
        ..Gqa::default()
    };
    let rotary = |gqa: Gqa| Gqa {
        rotary: true,
        attrs: vec![("do_rotary", i(1))],
        ..gqa
    };
    add("GqaPrompt", gqa(g(3, 0, 2, 1)));
    add("GqaPacked", packed(gqa(g(3, 2, 4, 2))));
    add(
        "GqaMaskedLengths",
        masked(gqa(g(3, 2, 2, 1)), &[1, 1, 1, 1, 1]),
    );
    // A prompt padded on the right: the last position is no key.
    add(
        "GqaMaskedPadding",
        masked(gqa(g(4, 0, 2, 1)), &[1, 1, 1, 0]),
    );
    // A token after such a prompt, whose cache ends in padding, and by an option
    // no kernel computes, whose lengths are `[batch, 1]` too.
    let after_padding = [1, 1, 1, 0, 1];
    add(
        "GqaMaskedPast",
        masked(gqa(rotary(g(1, 4, 2, 1))), &after_padding),
    );
    let smooth = Gqa {
        attrs: vec![("smooth_softmax", i(1)), ("qk_norm_epsilon", f(1e-6))],
        ..g(1, 4, 2, 1)
    };
    add("GqaMaskedPastSmooth", masked(gqa(smooth), &after_padding));
    add("GqaPast", gqa(g(1, 3, 4, 2)));
    add("GqaPastPrompt", gqa(g(2, 3, 2, 2)));
    add("GqaRotary", gqa(rotary(g(3, 2, 2, 1))));
    add(
        "GqaRotaryPresentKey",
        gqa(Gqa {
            output: 1,
            ..rotary(g(2, 1, 2, 1))
        }),
    );
    add(
        "GqaHalfRotaryPresentKey",
        over_halves(
            gqa(Gqa {
                output: 1,
                ..rotary(g(2, 1, 2, 1))
            }),
            &["Q", "K", "V", "PK", "PV", "C", "N"],
        ),
    );
    add(
        "GqaPresentValue",
        gqa(Gqa {
            output: 2,
            ..g(2, 2, 2, 1)
        }),
    );
    add(
        "GqaWindow",
        gqa(Gqa {
            attrs: vec![("local_window_size", i(2))],
            ..g(5, 0, 2, 1)
        }),
    );
    add(
        "GqaWindowPast",
        gqa(Gqa {
            attrs: vec![("local_window_size", i(3))],
            ..g(2, 4, 2, 1)
        }),
    );
    add(
        "GqaScaleSoftcap",
        gqa(Gqa {
            attrs: vec![("scale", f(0.75)), ("softcap", f(1.5))],
            ..g(3, 1, 2, 1)
        }),
    );
    let lowest = -3.402_823_466_385_288_6e38;
    add(
        "GqaBias",
        gqa(Gqa {
            bias: Some(vec![0.0, lowest, 0.5, 0.0, 0.0, -1.0]),
            ..g(2, 1, 2, 1)
        }),
    );
    add(
        "GqaRotaryBias",
        gqa(Gqa {
            bias: Some(vec![0.0, 0.0, -2.0, lowest, 0.0, 0.0]),
            ..rotary(g(2, 1, 2, 1))
        }),
    );
    // A sink above every score takes most of each softmax and one below takes
    // little. Under a window, the sink joins the positions the window keeps.
    add(
        "GqaSink",
        gqa(Gqa {
            sink: Some(vec![4.0, -2.0]),
            ..g(3, 1, 2, 1)
        }),
    );
    add(
        "GqaSinkWindow",
        gqa(Gqa {
            attrs: vec![("local_window_size", i(2))],
            sink: Some(vec![0.5, 30.0]),
            ..g(4, 2, 2, 1)
        }),
    );
    add(
        "GqaHalfSink",
        over_halves(
            gqa(Gqa {
                sink: Some(vec![1.0, -1.0]),
                ..g(2, 2, 2, 1)
            }),
            &["Q", "K", "V", "PK", "PV", "H"],
        ),
    );

    add("NBits", nbits(40, 4, 32, true, false));
    add("NBitsBias", nbits(64, 4, 32, false, true));
    add("NBits2", nbits(32, 2, 16, true, false));
    add("NBits8", nbits(16, 8, 16, false, false));
    // onnxruntime documents no default for `bits`; the run takes 4.
    add(
        "NBitsDefaultBits",
        without(nbits(40, 4, 32, true, false), &["bits"]),
    );
    // Over halves, a product past a half's range that its bias brings back.
    add(
        "NBitsHalfBias",
        over_halves(
            Spec::new(
                &[("A", floats(&[1, 1, 16], &[4096.0; 16]))],
                one(
                    "com.microsoft.MatMulNBits",
                    &["A", "B", "W", "", "", "C"],
                    &[
                        ("K", i(16)),
                        ("N", i(3)),
                        ("bits", i(8)),
                        ("block_size", i(16)),
                    ],
                ),
            )
            .inits(&[
                ("B", integers(UINT8, &[3, 1, 16], &[129; 48])),
                ("W", floats(&[3, 1], &[1.0, 1.0, 1.0])),
                ("C", floats(&[3], &[-32768.0, -32768.0, -32768.0])),
            ])
            .microsoft(),
            &["A", "W", "C"],
        ),
    );

    // More picks than experts: each expert's rows, masked.
    add("QMoePrompt", qmoe(3, false, true, &[], 0));
    // One token picks fewer experts than there are: those experts alone.
    add("QMoeStep", qmoe(1, false, true, &[], 0));
    // onnxruntime weighs the picks as normalized whether or not
    // `normalize_routing_weights` is set, so the definition computes this one.
    add(
        "QMoeUnnormalized",
        qmoe(3, false, true, &[("normalize_routing_weights", i(0))], 0).exact(qmoe_exact),
    );
    add("QMoeZeroPoints", qmoe(3, true, false, &[], 0));
    let half_operands = ["X", "R", "S1", "B1", "S2", "B2"];
    add(
        "QMoeHalf",
        over_halves(qmoe(3, false, true, &[], 0), &half_operands),
    );
    add(
        "QMoeHalfStep",
        over_halves(qmoe(1, false, true, &[], 0), &half_operands),
    );
    // onnxruntime parts from the definition over two layers far more than over one,
    // so the definition computes this one.
    add(
        "QMoeLayers",
        qmoe_layers(3)
            .exact(qmoe_exact)
            .holding("6 * QMOE_LAYERS_EXPERT_BYTES"),
    );

    let axes = [("gather_axis", i(0)), ("quantize_axis", i(1))];
    add("GatherBlocks", gather_blocks(40, 32, true, &axes));
    add("GatherBlocksCentered", gather_blocks(64, 32, false, &axes));
    add("GatherBlocksDefaultAxes", gather_blocks(32, 32, true, &[]));
    // onnxruntime documents no default for these; the run takes 4 bits in
    // blocks of 128.
    add(
        "GatherBlocksDefaultPacking",
        without(
            gather_blocks(256, 128, true, &axes),
            &["bits", "block_size"],
        ),
    );
}

/// Each at every opset version whose form differs, and an attribute on each side
/// of where the decomposition takes the other branch.
#[allow(clippy::too_many_lines)]
fn activations(add: &mut impl FnMut(&str, Spec)) {
    let unary = |op: &str, opset: i64, attrs: &[(&str, Attr)]| unary(op, attrs).opset(opset);
    add("LeakyRelu", unary("LeakyRelu", 16, &[]));
    add(
        "LeakyReluSteep",
        unary("LeakyRelu", 16, &[("alpha", f(1.5))]),
    );
    add(
        "LeakyReluNegative",
        unary("LeakyRelu", 6, &[("alpha", f(-0.5))]),
    );
    add(
        "PRelu",
        Spec::new(
            &[("A", float(&[2, 3])), ("S", float(&[3]))],
            one("PRelu", &["A", "S"], &[]),
        )
        .opset(16),
    );
    // Products past f32's 24 bits of mantissa, which only i64 holds exactly.
    add(
        "PReluInt64",
        Spec::new(
            &[
                (
                    "A",
                    int64(&[2, 3], &[-16_777_217, 5, -3, 7, -33_554_433, 0]),
                ),
                ("S", int64(&[3], &[3, 2, 5])),
            ],
            one("PRelu", &["A", "S"], &[]),
        )
        .opset(16)
        .out(INT64),
    );
    // A runtime int32 slopes by an int32 weight; neither the feed nor the fetch
    // holds an int32, so the graph casts to one and back.
    add(
        "PReluInt32Weight",
        Spec::new(
            &[("A", int64(&[2, 3], &[-7, 5, -3, 7, -11, 0]))],
            vec![
                node("Cast", &["A"], &["N"], &[to(INT32)]),
                node("PRelu", &["N", "S"], &["R"], &[]),
                node("Cast", &["R"], &["Y"], &[to(INT64)]),
            ],
        )
        .inits(&[("S", integers(INT32, &[3], &[3, 2, 5]))])
        .opset(16)
        .out(INT64),
    );
    add("Elu", unary("Elu", 6, &[]));
    add("EluNegative", unary("Elu", 6, &[("alpha", f(-0.5))]));
    add("Selu", unary("Selu", 6, &[]));
    add(
        "SeluScaled",
        unary("Selu", 6, &[("alpha", f(2.0)), ("gamma", f(0.5))]),
    );
    add("Celu", unary("Celu", 12, &[("alpha", f(2.0))]));
    add("HardSigmoid", unary("HardSigmoid", 6, &[]));
    add(
        "HardSigmoidSteep",
        unary("HardSigmoid", 6, &[("alpha", f(0.5)), ("beta", f(0.25))]),
    );
    add("HardSwish", unary("HardSwish", 14, &[]));
    add("Softplus", unary("Softplus", 13, &[]));
    add(
        "SoftplusFar",
        Spec::new(
            &[(
                "A",
                floats(&[2, 3], &[100.0, -100.0, 0.0, 20.0, -20.0, 1e-3]),
            )],
            one("Softplus", &["A"], &[]),
        ),
    );
    add("Softsign", unary("Softsign", 13, &[]));
    add("Mish", unary("Mish", 18, &[]));
    add(
        "ReciprocalOfZero",
        Spec::new(
            &[("A", floats(&[2, 3], &[0.0, -0.0, 2.0, -0.5, 3.0, 0.25]))],
            one("Reciprocal", &["A"], &[]),
        ),
    );
    add("Swish", unary("Swish", 24, &[]));
    add("SwishScaled", unary("Swish", 24, &[("alpha", f(0.5))]));
    // `halves` holds 1, where the default threshold is not passed.
    add("ThresholdedRelu", unary("ThresholdedRelu", 10, &[]));
    add(
        "ThresholdedReluBelowZero",
        unary("ThresholdedRelu", 10, &[("alpha", f(-1.5))]),
    );
    add("Shrink", unary("Shrink", 9, &[]));
    // `halves` holds ±1.5, the bounds themselves.
    add(
        "ShrinkBiased",
        unary("Shrink", 9, &[("lambd", f(1.5)), ("bias", f(0.5))]),
    );
    // A fractional bias against integers, which no element of `x` can hold,
    // some of them past f32's 24 bits of mantissa.
    add(
        "ShrinkInt64",
        Spec::new(
            &[(
                "A",
                int64(&[2, 4], &[-16_777_219, -3, -2, -1, 1, 2, 3, 16_777_219]),
            )],
            one("Shrink", &["A"], &[("lambd", f(1.5)), ("bias", f(0.5))]),
        )
        .opset(9)
        .out(INT64),
    );
    add(
        "SignEdges",
        Spec::new(
            &[(
                "A",
                floats(
                    &[2, 3],
                    &[f64::NEG_INFINITY, 0.0, -0.0, f64::INFINITY, -0.25, 3.0],
                ),
            )],
            one("Sign", &["A"], &[]),
        ),
    );
    add(
        "SignInt64",
        Spec::new(
            &[("A", int64(&[2, 2], &[-7, 0, 5, -16_777_217]))],
            one("Sign", &["A"], &[]),
        )
        .out(INT64),
    );
    add("SumOfThree", of_three("Sum"));
    add("SumOfOne", unary("Sum", 13, &[]));
    add("MeanOfThree", of_three("Mean"));
    gated_units(add);
}

fn layer_normalizations(add: &mut impl FnMut(&str, Spec)) {
    // A [2, 3, 4] operand normalized over its axes from `axis`, the last where
    // it is left out, which the scale's dims and the shift's, where `shifted`,
    // are those of.
    let normalization = |op: &str, axis: Option<i64>, shifted: bool, attrs: &[(&str, Attr)]| {
        let from = axis.unwrap_or(-1).rem_euclid(3);
        let normalized = &[2, 3, 4][usize::try_from(from).unwrap()..];
        let mut inputs = vec![("A", float(&[2, 3, 4])), ("S", float(normalized))];
        let mut operands = vec!["A", "S"];
        if shifted {
            inputs.push(("B", float(normalized)));
            operands.push("B");
        }
        let mut attrs = attrs.to_vec();
        attrs.extend(axis.map(|a| ("axis", i(a))));
        let opset = if op == "LayerNormalization" { 17 } else { 23 };
        Spec::new(&inputs, one(op, &operands, &attrs)).opset(opset)
    };
    add(
        "LayerNormalization",
        normalization("LayerNormalization", Some(-2), true, &[]),
    );
    add(
        "LayerNormalizationLast",
        normalization("LayerNormalization", None, false, &[("epsilon", f(0.5))]),
    );
    add(
        "RMSNormalization",
        normalization("RMSNormalization", Some(-2), false, &[]),
    );
    add(
        "LayerNormalizationFront",
        normalization("LayerNormalization", Some(1), true, &[]),
    );
    add(
        "RMSNormalizationFront",
        normalization("RMSNormalization", Some(2), false, &[]),
    );
}

#[allow(clippy::too_many_lines)]
fn logic(add: &mut impl FnMut(&str, Spec)) {
    // A comparison of A and B. `halves` gives A and B the same leading
    // elements, so each direction meets equals.
    let compared = |op: &str, a: T, b: T| {
        Spec::new(
            &[("A", a), ("B", b)],
            floated(vec![node(op, &["A", "B"], &["M"], &[])]),
        )
    };
    for op in ["Equal", "Greater", "GreaterOrEqual", "Less", "LessOrEqual"] {
        add(
            &format!("{op}Broadcast"),
            compared(op, float(&[2, 3]), float(&[3])),
        );
    }
    // A NaN equals nothing, itself among them, and -0 equals 0.
    let inf = f64::INFINITY;
    let odd = [f64::NAN, 0.0, -0.0, inf, -inf, 1.5];
    let paired = [f64::NAN, -0.0, 0.0, inf, inf, f64::NAN];
    for op in ["Equal", "Greater", "GreaterOrEqual", "Less", "LessOrEqual"] {
        add(
            &format!("{op}Edges"),
            compared(op, floats(&[6], &odd), floats(&[6], &paired)),
        );
    }
    // Past f32's 24 bits of mantissa, two int64s a float would round together
    // still differ.
    let p53 = 9_007_199_254_740_993;
    for op in ["Equal", "Greater", "LessOrEqual"] {
        add(
            &format!("{op}Int64"),
            compared(
                op,
                int64(&[2, 2], &[5, -3, 0, p53]),
                int64(&[2], &[5, p53 - 1]),
            ),
        );
    }
    // The bools `P`, where A is above 0, and `Q`, where B is below, each
    // compared with zeros of its own shape.
    let signs = || {
        vec![
            node("Greater", &["A", "ZA"], &["P"], &[]),
            node("Less", &["B", "ZB"], &["Q"], &[]),
        ]
    };
    let zeros = |a: &[i64]| {
        vec![
            ("ZA".to_string(), floats(a, &vec![0.0; count(a)])),
            ("ZB".to_string(), floats(&[3], &[0.0; 3])),
        ]
    };
    // Before opset 7, `op` aligns its second operand at A's axis 1 where
    // `broadcast` says to; the oracle unsqueezes it there instead.
    let at_axis = |op: &str, pre: Vec<Node>, operands: [&str; 2], inits: Named| {
        let [a, b] = operands;
        let mut nodes = pre.clone();
        nodes.push(node(
            op,
            &[a, b],
            &["M"],
            &[("broadcast", i(1)), ("axis", i(1))],
        ));
        let mut oracle_nodes = pre;
        oracle_nodes.push(node("Unsqueeze", &[b, "S"], &["U"], &[]));
        oracle_nodes.push(node(op, &[a, "U"], &["M"], &[]));
        let mut oracle_inits = inits.clone();
        oracle_inits.push(("S".to_string(), int64(&[1], &[1])));
        let mut spec = Spec::new(
            &[("A", float(&[2, 3, 4])), ("B", float(&[3]))],
            floated(nodes),
        )
        .opset(6);
        spec.inits = inits;
        spec.oracle = Some(Oracle {
            inits: Some(oracle_inits),
            nodes: Some(floated(oracle_nodes)),
            opset: Some(13),
            ..Oracle::default()
        });
        spec
    };
    add(
        "GreaterAtAxis",
        at_axis("Greater", Vec::new(), ["A", "B"], Vec::new()),
    );
    add(
        "OrAtAxis",
        at_axis("Or", signs(), ["P", "Q"], zeros(&[2, 3, 4])),
    );
    add(
        "Not",
        Spec::new(
            &[("A", float(&[2, 3]))],
            floated(vec![
                node("Greater", &["A", "ZA"], &["P"], &[]),
                node("Not", &["P"], &["M"], &[]),
            ]),
        )
        .inits(&[("ZA", floats(&[2, 3], &[0.0; 6]))]),
    );
    // A logical operator over `P` broadcast against `Q`.
    for (name, op) in [
        ("AndBroadcast", "And"),
        ("OrBroadcast", "Or"),
        ("XorBroadcast", "Xor"),
        ("EqualBools", "Equal"),
    ] {
        let mut nodes = signs();
        nodes.push(node(op, &["P", "Q"], &["M"], &[]));
        let mut spec = Spec::new(&[("A", float(&[2, 3])), ("B", float(&[3]))], floated(nodes));
        spec.inits = zeros(&[2, 3]);
        add(name, spec);
    }
    // `op` over the int64s `A` and `B` cast to `ty`, its result cast back.
    let in_type = |op: &str, ty: i32, a: &[i64], b: Option<&[i64]>, attrs: &[(&str, Attr)]| {
        let dims = [a.len() as i64];
        let mut inputs = vec![("A", int64(&dims, a))];
        let mut nodes = vec![node("Cast", &["A"], &["XA"], &[to(ty)])];
        let mut operands = vec!["XA"];
        if let Some(b) = b {
            inputs.push(("B", int64(&dims, b)));
            nodes.push(node("Cast", &["B"], &["XB"], &[to(ty)]));
            operands.push("XB");
        }
        nodes.push(node(op, &operands, &["Z"], attrs));
        nodes.push(node("Cast", &["Z"], &["Y"], &[to(INT64)]));
        Spec::new(&inputs, nodes).out(INT64).opset(18)
    };
    // Every bit apart and together, and each type's extremes.
    let bits_u8: [&[i64]; 2] = [
        &[0, 1, 85, 170, 255, 15, 240, 128],
        &[255, 0, 170, 85, 255, 51, 60, 1],
    ];
    let bits_i32: [&[i64]; 2] = [
        &[0, -1, 5, -6, -2_147_483_648, 2_147_483_647, 12345, -98765],
        &[-1, 3, -3, 7, -1, 1, -256, 4096],
    ];
    let bits_i64: [&[i64]; 2] = [
        &[
            0,
            -1,
            1_099_511_627_779,
            -1_125_899_906_842_624,
            5,
            -6,
            12345,
            -98765,
        ],
        &[-1, 1_099_511_627_776, -3, 4_294_967_296, -1, 1, -256, 4096],
    ];
    for (suffix, ty, [a, b]) in [
        ("Uint8", UINT8, bits_u8),
        ("Int32", INT32, bits_i32),
        ("Int64", INT64, bits_i64),
    ] {
        for op in ["BitwiseAnd", "BitwiseOr", "BitwiseXor"] {
            add(&format!("{op}{suffix}"), in_type(op, ty, a, Some(b), &[]));
        }
        add(
            &format!("BitwiseNot{suffix}"),
            in_type("BitwiseNot", ty, a, None, &[]),
        );
        add(
            &format!("EqualBits{suffix}"),
            in_type("Equal", ty, a, Some(b), &[]),
        );
    }
    // Opset 11 shifts only unsigned types, and leaves an amount past the width
    // open.
    for direction in ["LEFT", "RIGHT"] {
        let name = format!("BitShift{}Uint8", &direction[..1]);
        add(
            &name,
            in_type(
                "BitShift",
                UINT8,
                &[1, 255, 128, 37, 200, 3, 255, 255],
                Some(&[0, 1, 7, 3, 2, 5, 8, 9]),
                &[("direction", s(direction))],
            )
            .opset(11),
        );
    }
    // Opset 28 shifts signed types too, and defines every amount.
    let shifted: [(&str, i32, &[i64], &[i64]); 3] = [
        (
            "Uint8",
            UINT8,
            &[1, 255, 128, 37, 200, 3, 255, 255],
            &[0, 1, 7, 3, 8, 9, 200, 2],
        ),
        (
            "Int32",
            INT32,
            &[1, -1, -128, 5, -7, 1000, -1000, 3],
            &[0, 1, 31, -1, 40, 31, 32, 2],
        ),
        (
            "Int64",
            INT64,
            &[1, -1, -128, 5, -7, 1000, -1000, 3],
            &[0, 1, 63, -1, 64, 40, 100, 2],
        ),
    ];
    for direction in ["LEFT", "RIGHT"] {
        for (suffix, ty, a, b) in shifted {
            add(
                &format!("BitShift{}{suffix}Opset28", &direction[..1]),
                in_type("BitShift", ty, a, Some(b), &[("direction", s(direction))])
                    .opset(28)
                    .exact(shift_exact),
            );
        }
    }
    let tested = |op: &str, attrs: &[(&str, Attr)]| {
        Spec::new(
            &[("A", floats(&[6], &odd))],
            floated(vec![node(op, &["A"], &["M"], attrs)]),
        )
    };
    add("IsNaN", tested("IsNaN", &[]));
    add("IsInf", tested("IsInf", &[]));
    add(
        "IsInfPositive",
        tested("IsInf", &[("detect_negative", i(0))]),
    );
    add(
        "IsInfNegative",
        tested("IsInf", &[("detect_positive", i(0))]),
    );
    add(
        "IsInfNeither",
        tested(
            "IsInf",
            &[("detect_negative", i(0)), ("detect_positive", i(0))],
        ),
    );
}

/// `op` of opset `opset` over its one operand A.
fn over_one(op: &str, opset: i64, a: T, attrs: &[(&str, Attr)]) -> Spec {
    Spec::new(&[("A", a)], one(op, &["A"], attrs)).opset(opset)
}

/// A composite reduction names its axes as an attribute before opset 18 and as
/// an operand from it.
#[allow(clippy::too_many_lines)]
fn reductions(add: &mut impl FnMut(&str, Spec)) {
    let reduction = over_one;
    let inf = f64::INFINITY;
    // The same, along the axes its operand X names.
    let by_operand = |op: &str, opset: i64, a: T, axes: &[i64], attrs: &[(&str, Attr)]| {
        Spec::new(&[("A", a)], one(op, &["A", "X"], attrs))
            .inits(&[("X", int64(&[axes.len() as i64], axes))])
            .opset(opset)
    };
    // Every sum ReduceLogSum takes is positive.
    let positive: Vec<f64> = (1..=24).map(|v| f64::from(v) / 4.0).collect();
    add(
        "ReduceSumSquareKept",
        reduction(
            "ReduceSumSquare",
            13,
            float(&[2, 3, 4]),
            &[("axes", ints(&[1]))],
        ),
    );
    add(
        "ReduceSumSquareOperand",
        by_operand(
            "ReduceSumSquare",
            18,
            float(&[2, 3, 4]),
            &[-1],
            &[("keepdims", i(0))],
        ),
    );
    // Each integer reduction's first column sums past f32's 24 bits of
    // mantissa, so a step taken in f32 rounds it.
    let integer_reduction = |op: &str, values: &[i64]| {
        reduction(op, 13, int64(&[2, 3], values), &[("axes", ints(&[0]))]).out(INT64)
    };
    add(
        "ReduceSumSquareInt64",
        integer_reduction("ReduceSumSquare", &[4097, -2, 3, 0, -5, 6]),
    );
    add(
        "ReduceL1Int64",
        integer_reduction("ReduceL1", &[16_777_217, -2, 3, -2, -5, 7]),
    );
    add(
        "ReduceL2Int64",
        integer_reduction("ReduceL2", &[1, -2, 3, 4, -5, 7]),
    );
    // Squares summing past f32's mantissa, whose root a step in f32 rounds.
    add(
        "ReduceL2Int64Wide",
        integer_reduction("ReduceL2", &[16_777_217, 2_000_000_000, 3, 3, 1, 7]),
    );
    add(
        "ReduceLogSumInt64",
        integer_reduction("ReduceLogSum", &[1, 2, 3, 40, 50, 60]),
    );
    // Neither the feed nor the fetch holds an int32, so the graph casts to one
    // and back.
    add(
        "ReduceL1Int32",
        Spec::new(
            &[("A", int64(&[2, 3], &[16_777_217, -2, 3, -2, -5, 7]))],
            vec![
                node("Cast", &["A"], &["N"], &[to(INT32)]),
                node("ReduceL1", &["N"], &["R"], &[("axes", ints(&[0]))]),
                node("Cast", &["R"], &["Y"], &[to(INT64)]),
            ],
        )
        .out(INT64),
    );
    add(
        "ReduceL1",
        reduction(
            "ReduceL1",
            13,
            float(&[2, 3, 4]),
            &[("axes", ints(&[0, 2]))],
        ),
    );
    add(
        "ReduceL2All",
        reduction("ReduceL2", 13, float(&[2, 3, 4]), &[]),
    );
    add(
        "ReduceLogSum",
        reduction(
            "ReduceLogSum",
            13,
            floats(&[2, 3, 4], &positive),
            &[("axes", ints(&[1])), ("keepdims", i(0))],
        ),
    );
    // An empty set of axes still takes the steps around the sum.
    add(
        "ReduceLogSumNoop",
        reduction(
            "ReduceLogSum",
            18,
            floats(&[2, 3, 4], &positive),
            &[("noop_with_empty_axes", i(1))],
        ),
    );
    // Values past a half's range, and their products and squares further.
    let over_wide_halves = |op: &str| {
        over_halves(
            reduction(
                op,
                13,
                floats(&[2, 3], &[300.0, -400.0, 0.5, 250.0, 1.0, -2.0]),
                &[("axes", ints(&[1]))],
            ),
            &["A"],
        )
    };
    // A fold by comparison or product, each over its axes as an attribute
    // before opset 18, as an operand from it, and over none.
    for op in ["ReduceMax", "ReduceMin", "ReduceProd"] {
        add(
            &format!("{op}Kept"),
            reduction(op, 13, float(&[2, 3, 4]), &[("axes", ints(&[1]))]),
        );
        add(
            &format!("{op}Operand"),
            by_operand(op, 18, float(&[2, 3, 4]), &[0, -1], &[("keepdims", i(0))]),
        );
        add(
            &format!("{op}All"),
            reduction(op, 13, float(&[2, 3, 4]), &[]),
        );
        add(
            &format!("{op}Noop"),
            reduction(op, 18, float(&[2, 3]), &[("noop_with_empty_axes", i(1))]),
        );
        // Over an empty axis: the fold's identity, minus infinity for a
        // maximum, infinity for a minimum and 1 for a product.
        add(
            &format!("{op}Empty"),
            by_operand(op, 18, float(&[2, 0, 3]), &[1], &[("keepdims", i(0))]),
        );
        // Past f32's mantissa, which a step in f32 rounds.
        add(
            &format!("{op}Int64"),
            integer_reduction(op, &[16_777_217, -2, 3, -16_777_219, 5, -7]),
        );
        // Over an empty axis of int32: the element's least or greatest value,
        // which i64's would wrap to 0 or -1.
        add(
            &format!("{op}Int32Empty"),
            Spec::new(
                &[("A", int64(&[2, 0], &[]))],
                vec![
                    node("Cast", &["A"], &["N"], &[to(INT32)]),
                    node(op, &["N"], &["R"], &[("axes", ints(&[1]))]),
                    node("Cast", &["R"], &["Y"], &[to(INT64)]),
                ],
            )
            .out(INT64),
        );
        add(&format!("{op}Half"), over_wide_halves(op));
    }
    // A product past 2^53 that an i64 holds. onnxruntime rounds the first
    // column's 9223372030926249001 to 9223372030926248960.
    add(
        "ReduceProdInt64Wide",
        integer_reduction("ReduceProd", &[3_037_000_499, -2, 3, 3_037_000_499, 5, -7])
            .exact(column_product_exact),
    );
    add(
        "GlobalAveragePool",
        reduction("GlobalAveragePool", 13, float(&[1, 2, 3, 3]), &[]),
    );
    add(
        "GlobalAveragePool1d",
        reduction("GlobalAveragePool", 13, float(&[2, 3, 4]), &[]),
    );
    let mvn = "MeanVarianceNormalization";
    add(mvn, reduction(mvn, 13, float(&[2, 3, 2, 2]), &[]));
    add(
        "MeanVarianceNormalizationAxes",
        reduction(mvn, 13, float(&[2, 3, 4]), &[("axes", ints(&[1, 2]))]),
    );
    add(
        "MeanVarianceNormalization9",
        reduction(mvn, 9, float(&[2, 3, 2, 2]), &[]),
    );
    // Channel 1 holds one value throughout, so its variance is 0 but for
    // rounding, and onnxruntime divides 0 by 0 where its own is. A backend
    // whose sum rounds otherwise has a NaN where onnxruntime has none, or none
    // where it has one.
    let constant_channel: Vec<f64> = (0..24)
        .map(|i| {
            if (i / 4) % 3 == 1 {
                0.1
            } else {
                f64::from(i) / 8.0
            }
        })
        .collect();
    add(
        "MeanVarianceNormalizationConstant",
        reduction(mvn, 13, floats(&[2, 3, 2, 2], &constant_channel), &[]).decided_by_rounding(),
    );
    add(
        "MeanVarianceNormalization9Constant",
        reduction(mvn, 9, floats(&[2, 3, 2, 2], &constant_channel), &[]).decided_by_rounding(),
    );
    add("ReduceL2Half", over_wide_halves("ReduceL2"));

    // Elements whose `exp` overflows, or leaves the softmax 0 beside a greater
    // one.
    let far = || floats(&[2, 3], &[1000.0, 999.0, -1000.0, 200.0, 0.0, 200.5]);
    add(
        "LogSoftmax",
        reduction("LogSoftmax", 13, float(&[2, 3, 4]), &[]),
    );
    add(
        "LogSoftmaxFront",
        reduction("LogSoftmax", 13, float(&[2, 3, 4]), &[("axis", i(0))]),
    );
    let overflowing = floats(&[2, 3], &[1000.0, 999.0, 998.0, 199.0, 200.0, 200.5]);
    add(
        "LogSoftmaxOverflow",
        reduction("LogSoftmax", 13, overflowing, &[]),
    );
    let apart = floats(&[2, 3], &[1000.0, 0.0, -1000.0, -200.0, 0.0, 200.0]);
    add("LogSoftmaxFar", reduction("LogSoftmax", 13, apart, &[]));
    // Before opset 13, every axis from `axis` on, 1 by default, is one.
    add(
        "LogSoftmaxFlattened",
        reduction("LogSoftmax", 11, float(&[2, 3, 4]), &[]),
    );
    add(
        "LogSoftmaxHalf",
        over_halves(
            reduction("LogSoftmax", 13, float(&[2, 3]), &[("axis", i(-1))]),
            &["A"],
        ),
    );
    add(
        "ReduceLogSumExp",
        reduction(
            "ReduceLogSumExp",
            13,
            float(&[2, 3, 4]),
            &[("axes", ints(&[1]))],
        ),
    );
    add(
        "ReduceLogSumExpOperand",
        by_operand(
            "ReduceLogSumExp",
            18,
            float(&[2, 3, 4]),
            &[0, -1],
            &[("keepdims", i(0))],
        ),
    );
    add(
        "ReduceLogSumExpAll",
        reduction("ReduceLogSumExp", 13, float(&[2, 3]), &[("keepdims", i(0))]),
    );
    add(
        "ReduceLogSumExpNoop",
        reduction(
            "ReduceLogSumExp",
            18,
            float(&[2, 3]),
            &[("noop_with_empty_axes", i(1))],
        ),
    );
    add(
        "ReduceLogSumExpFar",
        reduction("ReduceLogSumExp", 13, far(), &[("axes", ints(&[1]))]),
    );
    add(
        "ReduceLogSumExpInfinite",
        reduction(
            "ReduceLogSumExp",
            13,
            floats(&[3, 2], &[-inf, -inf, inf, 1.0, -inf, 2.0]),
            &[("axes", ints(&[1]))],
        ),
    );
    add(
        "ReduceLogSumExpEmpty",
        by_operand(
            "ReduceLogSumExp",
            18,
            float(&[2, 0, 3]),
            &[1],
            &[("keepdims", i(0))],
        ),
    );
    // Each lane holds its greatest element twice, and the first is taken.
    let tied = || {
        floats(
            &[2, 3, 2],
            &[
                1.0, 3.0, 2.0, 3.0, 2.0, 0.0, -1.0, -2.0, -1.0, -3.0, -4.0, -2.0,
            ],
        )
    };
    add("Hardmax", reduction("Hardmax", 13, tied(), &[]));
    add(
        "HardmaxMiddle",
        reduction("Hardmax", 13, tied(), &[("axis", i(1))]),
    );
    add(
        "HardmaxNegative",
        reduction("Hardmax", 13, tied(), &[("axis", i(-2))]),
    );
    add("HardmaxFlattened", reduction("Hardmax", 11, tied(), &[]));
    add(
        "ArgMin",
        reduction("ArgMin", 13, tied(), &[("axis", i(1))]).out(INT64),
    );
    add(
        "ArgMinDropped",
        reduction(
            "ArgMin",
            13,
            scattered(&[2, 3, 4]),
            &[("axis", i(-1)), ("keepdims", i(0))],
        )
        .out(INT64),
    );
    for op in ["GlobalMaxPool", "GlobalLpPool"] {
        add(op, reduction(op, 13, float(&[1, 2, 3, 3]), &[]));
        add(
            &format!("{op}1d"),
            reduction(op, 13, float(&[2, 3, 4]), &[]),
        );
    }
    add(
        "GlobalLpPoolOne",
        reduction("GlobalLpPool", 13, float(&[2, 3, 4]), &[("p", i(1))]),
    );
    add(
        "GlobalLpPoolThree",
        reduction("GlobalLpPool", 13, float(&[2, 3, 4]), &[("p", i(3))]),
    );
    // The first row's norm is 0.
    let with_zero_row = || floats(&[2, 3], &[0.0, 0.0, 0.0, 3.0, -4.0, 1.0]);
    add(
        "LpNormalization",
        reduction("LpNormalization", 22, with_zero_row(), &[]),
    );
    add(
        "LpNormalizationOne",
        reduction(
            "LpNormalization",
            1,
            float(&[2, 3, 4]),
            &[("p", i(1)), ("axis", i(1))],
        ),
    );
}

fn channel_normalizations(add: &mut impl FnMut(&str, Spec)) {
    // Four channels, each with its own scale and shift.
    let channels = [
        ("C", floats(&[4], &[1.0, -0.5, 2.0, 0.25])),
        ("B", floats(&[4], &[0.5, 0.0, -1.0, 3.0])),
    ];
    let channelwise = |op: &str, opset: i64, a: T, attrs: &[(&str, Attr)]| {
        Spec::new(&[("A", a)], one(op, &["A", "C", "B"], attrs))
            .inits(&channels)
            .opset(opset)
    };
    add(
        "InstanceNormalization",
        channelwise("InstanceNormalization", 6, float(&[2, 4, 2, 3]), &[]),
    );
    add(
        "InstanceNormalization1d",
        channelwise(
            "InstanceNormalization",
            22,
            float(&[2, 4, 5]),
            &[("epsilon", f(0.5))],
        ),
    );
    let groups = |n: i64| ("num_groups", i(n));
    add(
        "GroupNormalization",
        channelwise("GroupNormalization", 21, float(&[2, 4, 2, 3]), &[groups(2)]),
    );
    add(
        "GroupNormalization1d",
        channelwise(
            "GroupNormalization",
            21,
            float(&[2, 4, 5]),
            &[groups(1), ("epsilon", f(0.5))],
        ),
    );
    // Values whose squares pass a half's range.
    let wide: Vec<f64> = halves(24).iter().map(|v| v * 200.0).collect();
    add(
        "GroupNormalizationHalf",
        over_halves(
            channelwise(
                "GroupNormalization",
                21,
                floats(&[2, 4, 3], &wide),
                &[groups(2)],
            ),
            &["A", "C", "B"],
        )
        .exact(half_group_normalization_exact),
    );
    // The statistics are operands too, of `dims`.
    let batch = |opset: i64, a: T, dims: &[i64], attrs: &[(&str, Attr)]| {
        let n = count(dims);
        let variances: Vec<f64> = (1..=n).map(|v| v as f64 / 4.0).collect();
        let shifts: Vec<f64> = halves(n).iter().map(|v| -v).collect();
        Spec::new(
            &[("A", a)],
            one("BatchNormalization", &["A", "S", "B", "M", "V"], attrs),
        )
        .inits(&[
            ("S", floats(dims, &halves(n))),
            ("B", floats(dims, &shifts)),
            ("M", floats(dims, &vec![0.25; n])),
            ("V", floats(dims, &variances)),
        ])
        .opset(opset)
    };
    add(
        "BatchNormalization",
        batch(15, float(&[2, 3, 2, 2]), &[3], &[("epsilon", f(0.5))]),
    );
    add(
        "BatchNormalizationMatrix",
        batch(9, float(&[4, 3]), &[3], &[("momentum", f(0.5))]),
    );
    add(
        "BatchNormalizationVector",
        batch(15, float(&[4]), &[1], &[]),
    );
    add(
        "BatchNormalizationPerElement",
        batch(7, float(&[2, 3, 2]), &[3, 2], &[("spatial", i(0))]),
    );
    // onnxruntime runs it from opset 7 on, where inference needs no `is_test`.
    let mut tested_6 = batch(6, float(&[2, 3, 2, 2]), &[3], &[("is_test", i(1))]);
    tested_6.oracle = Some(Oracle {
        nodes: Some(one("BatchNormalization", &["A", "S", "B", "M", "V"], &[])),
        opset: Some(7),
        ..Oracle::default()
    });
    add("BatchNormalization6", tested_6);
}

fn gated_units(add: &mut impl FnMut(&str, Spec)) {
    let inf = f64::INFINITY;
    // onnxruntime has no kernel for either, so it runs the function each
    // specification gives: the gate's activation, times the value.
    let gated = |op: &str, opset: i64, a: T, gate: (&str, i64), attrs: &[(&str, Attr)]| {
        let inputs = [("A", a), ("B", float(&[2, 3]))];
        let mut spec = Spec::new(&inputs, one(op, &["A", "B"], attrs)).opset(opset);
        spec.oracle = Some(Oracle {
            nodes: Some(vec![
                node(gate.0, &["A"], &["G"], attrs),
                node("Mul", &["G", "B"], &["Y"], &[]),
            ]),
            opset: Some(gate.1),
            ..Oracle::default()
        });
        spec
    };
    let swish = ("Swish", 24);
    let gelu = ("Gelu", 20);
    let x = || float(&[2, 3]);
    add("SwiGLU", gated("SwiGLU", 28, x(), swish, &[]));
    add(
        "SwiGLUScaled",
        gated("SwiGLU", 28, x(), swish, &[("alpha", f(0.5))]),
    );
    add("GeGLU", gated("GeGLU", 29, gelu_tail(), gelu, &[]));
    let by_tanh = [("approximate", s("tanh"))];
    add("GeGLUTanh", gated("GeGLU", 29, gelu_tail(), gelu, &by_tanh));
    // Both sides of the 0.5 where the lowering changes form, and the values
    // the specification tabulates. Each tiny element is divided by itself, so
    // an error relative to it shows.
    for (op, edges) in [
        (
            "Expm1",
            [0.0, -inf, inf, 0.499, -0.5, 0.25, -0.499, 3.0, -20.0, 1.0],
        ),
        (
            "Log1p",
            [0.0, -1.0, inf, 0.499, -0.5, 0.25, -0.499, 3.0, 1e6, -0.75],
        ),
    ] {
        add(
            op,
            Spec::new(&[("A", floats(&[10], &edges))], one(op, &["A"], &[]))
                .opset(29)
                .exact(near_zero_exact),
        );
        add(
            &format!("{op}Tiny"),
            Spec::new(
                &[("A", floats(&[4], &[1e-8, -1e-8, 1e-4, -3e-3]))],
                vec![
                    node(op, &["A"], &["T"], &[]),
                    node("Div", &["T", "A"], &["Y"], &[]),
                ],
            )
            .opset(29)
            .exact(near_zero_exact),
        );
    }
}

#[allow(clippy::too_many_lines)]
fn layouts(add: &mut impl FnMut(&str, Spec)) {
    let blocks = |block: i64| ("blocksize", i(block));
    add(
        "DepthToSpace",
        over_one("DepthToSpace", 1, float(&[2, 8, 2, 3]), &[blocks(2)]),
    );
    add(
        "DepthToSpaceColumnFirst",
        over_one(
            "DepthToSpace",
            13,
            float(&[2, 8, 2, 3]),
            &[blocks(2), ("mode", s("CRD"))],
        ),
    );
    add(
        "SpaceToDepth",
        over_one("SpaceToDepth", 13, float(&[2, 2, 4, 6]), &[blocks(2)]),
    );
    // `DepthToSpace` in the same mode undoes it.
    add(
        "SpaceToDepthColumnFirst",
        Spec::new(
            &[("A", float(&[2, 2, 4, 6]))],
            one("SpaceToDepth", &["A"], &[blocks(2), ("mode", s("CRD"))]),
        )
        .opset(28)
        .exact(space_to_depth_exact),
    );

    // `A` padded by the operand `P`, and by what `inits` adds.
    let padded = |opset: i64, a: T, pads: &[i64], attrs: &[(&str, Attr)], more: &[(&str, T)]| {
        let mut inits = vec![("P", int64(&[pads.len() as i64], pads))];
        inits.extend_from_slice(more);
        let names: Vec<&str> = ["A", "P", "V", "X"]
            .into_iter()
            .map(|n| {
                if n == "A" || inits.iter().any(|(given, _)| *given == n) {
                    n
                } else {
                    ""
                }
            })
            .collect();
        let last = names.iter().rposition(|n| !n.is_empty()).unwrap();
        Spec::new(&[("A", a)], one("Pad", &names[..=last], attrs))
            .inits(&inits)
            .opset(opset)
    };
    let mode = |name: &str| ("mode", s(name));
    add(
        "PadByAttributes",
        over_one(
            "Pad",
            2,
            float(&[2, 3]),
            &[("pads", ints(&[0, 2, 1, 1])), ("value", f(1.5))],
        ),
    );
    add(
        "PadZeros",
        padded(13, float(&[2, 3, 2]), &[1, 0, 2, 0, 0, 1], &[], &[]),
    );
    add(
        "PadValueOnOneAxis",
        padded(
            18,
            float(&[2, 3, 2]),
            &[2, 1],
            &[],
            &[("V", floats(&[], &[1.5])), ("X", int64(&[1], &[-2]))],
        ),
    );
    // A negative pad removes elements.
    add(
        "PadCrops",
        padded(13, float(&[3, 4]), &[-1, 2, 1, -2], &[], &[]),
    );
    add(
        "PadInt64",
        padded(
            13,
            int64(&[2, 2], &[1, -2, 3, 4]),
            &[1, 0, 0, 1],
            &[],
            &[("V", int64(&[], &[-7]))],
        )
        .out(INT64),
    );
    add(
        "PadReflect",
        padded(13, float(&[3, 4]), &[2, 1, 1, 3], &[mode("reflect")], &[]),
    );
    add(
        "PadEdge",
        padded(13, float(&[3, 4]), &[2, 1, 1, 3], &[mode("edge")], &[]),
    );
    // More on each side than the axis holds.
    add(
        "PadWrap",
        padded(19, float(&[2, 3]), &[1, 4, 3, 5], &[mode("wrap")], &[]),
    );

    // Elements removed on one side and added on the other.
    add(
        "PadWrapCrops",
        padded(19, float(&[2, 5]), &[0, -1, 0, 2], &[mode("wrap")], &[]),
    );

    let tiled = |a: T, repeats: &[i64]| {
        Spec::new(&[("A", a)], one("Tile", &["A", "R"], &[]))
            .inits(&[("R", int64(&[repeats.len() as i64], repeats))])
    };
    add("Tile", tiled(float(&[2, 3]), &[2, 3]));
    add("TileMiddle", tiled(float(&[2, 3, 2]), &[1, 2, 1]));
    add("TileOnce", tiled(float(&[2, 3]), &[1, 1]));
    // onnxruntime runs no `Tile` before opset 6.
    let mut along = Spec::new(
        &[("A", float(&[2, 3, 2]))],
        one("Tile", &["A", "N", "X"], &[]),
    )
    .inits(&[("N", int64(&[], &[2])), ("X", int64(&[], &[1]))])
    .opset(1);
    along.oracle = Some(Oracle {
        inits: Some(named(&[("R", int64(&[3], &[1, 2, 1]))])),
        nodes: Some(one("Tile", &["A", "R"], &[])),
        opset: Some(13),
        ..Oracle::default()
    });
    add("TileAlongAxis", along);
}

/// The line of the .txt that states a tensor: its element type, its dims and
/// its elements, a float by its bits, so that the case reads back exactly what
/// was fed and computed.
fn write_line(lines: &mut String, head: &str, ty: i32, dims: &[i64], data: &Elements) {
    let joined = |words: Vec<String>| words.join(",");
    let (name, words) = match ty {
        FLOAT => (
            "f32",
            data.floats()
                .iter()
                .map(|v| (*v as f32).to_bits().to_string())
                .collect(),
        ),
        INT64 => ("i64", data.ints().iter().map(ToString::to_string).collect()),
        other => panic!("no spelling for element type {other}"),
    };
    let dims = joined(dims.iter().map(ToString::to_string).collect());
    writeln!(lines, "{head} {name} [{dims}] [{}]", joined(words))
        .expect("a String takes any write");
}

fn raw(ty: i32, values: &Elements) -> Vec<u8> {
    match ty {
        FLOAT => values
            .floats()
            .iter()
            .flat_map(|v| (*v as f32).to_le_bytes())
            .collect(),
        INT32 => values
            .ints()
            .iter()
            .flat_map(|v| i32::try_from(*v).expect("an int32 element").to_le_bytes())
            .collect(),
        UINT8 | FLOAT8E4M3FN => values
            .ints()
            .iter()
            .map(|v| u8::try_from(*v).expect("a uint8 element"))
            .collect(),
        INT8 => values
            .ints()
            .iter()
            .flat_map(|v| i8::try_from(*v).expect("an int8 element").to_le_bytes())
            .collect(),
        UINT16 => values
            .ints()
            .iter()
            .flat_map(|v| u16::try_from(*v).expect("a uint16 element").to_le_bytes())
            .collect(),
        INT16 => values
            .ints()
            .iter()
            .flat_map(|v| i16::try_from(*v).expect("an int16 element").to_le_bytes())
            .collect(),
        UINT32 => values
            .ints()
            .iter()
            .flat_map(|v| u32::try_from(*v).expect("a uint32 element").to_le_bytes())
            .collect(),
        BOOL => values.ints().iter().map(|v| u8::from(*v != 0)).collect(),
        INT64 => values.ints().iter().flat_map(|v| v.to_le_bytes()).collect(),
        other => panic!("no initializer of element type {other}"),
    }
}

fn feed(ty: i32, dims: &[i64], values: &Elements) -> DynValue {
    let value = match ty {
        FLOAT => Tensor::from_array((
            dims.to_vec(),
            values
                .floats()
                .iter()
                .map(|v| *v as f32)
                .collect::<Vec<_>>(),
        ))
        .map(Into::into),
        INT64 => Tensor::from_array((dims.to_vec(), values.ints().to_vec())).map(Into::into),
        other => panic!("no feed of element type {other}"),
    };
    value.expect("onnxruntime must hold the feed")
}

/// The model of case `name` over `spec`'s graph, computing `outputs`, each of an
/// element type.
fn model(
    name: &str,
    spec: &Spec,
    nodes: &[Node],
    inits: &Named,
    opset: i64,
    outputs: &[(&str, i32)],
) -> Vec<u8> {
    let initializers = inits
        .iter()
        .map(|(i, t)| {
            tensor_proto(
                i,
                t.ty,
                &t.dims,
                raw(t.ty, t.values.as_ref().expect("an initializer is valued")),
            )
        })
        .collect();
    let inputs = spec
        .inputs
        .iter()
        .map(|(i, t)| {
            let dims: Vec<Dim> = t.dims.iter().map(|d| Dim::Value(*d)).collect();
            value_info(i, t.ty, Some(&dims))
        })
        .collect();
    model_proto(
        Graph {
            name,
            nodes,
            initializers,
            inputs,
            outputs: outputs
                .iter()
                .map(|(output, ty)| value_info(output, *ty, None))
                .collect(),
        },
        opset,
        &spec.domains,
    )
}

/// What onnxruntime computes for `Y` from the model `bytes` over `feeds`, once it
/// has optimized the graph to `level`. Each output of `in_place` takes the buffer
/// of its input.
fn run(
    environment: &Environment,
    level: GraphOptimizationLevel,
    bytes: &[u8],
    feeds: Vec<(String, DynValue)>,
    in_place: &InPlace,
) -> Values {
    let mut session = single_threaded(environment)
        .with_optimization_level(level)
        .expect("onnxruntime must take the level")
        .commit_from_memory(bytes)
        .expect("onnxruntime must load the case");
    let mut binding = session
        .create_binding()
        .expect("onnxruntime must bind the case");
    binding
        .bind_output_to_device("Y", &MemoryInfo::default())
        .expect("onnxruntime must hold the output");
    for (input, value) in feeds {
        let Some((_, output)) = in_place.iter().find(|(written, _)| *written == input) else {
            binding
                .bind_input(input, &value)
                .expect("onnxruntime must take the feed");
            continue;
        };
        // Only a tensor onnxruntime allocated may be an output.
        let shared = value
            .downcast::<TensorValueType<f32>>()
            .expect("a float input")
            .clone();
        binding
            .bind_input(input, &shared)
            .and_then(|()| binding.bind_output(*output, shared))
            .expect("onnxruntime must write the feed in place");
    }
    let outputs = session
        .run_binding(&binding)
        .expect("onnxruntime must run the case");
    let y = &outputs["Y"];
    let (shape, data) = match y.dtype().tensor_type() {
        Some(TensorElementType::Float32) => {
            let (shape, data) = y.try_extract_tensor::<f32>().expect("a float output");
            (
                shape,
                Elements::Float(data.iter().map(|v| f64::from(*v)).collect()),
            )
        }
        Some(TensorElementType::Float16) => {
            let (shape, data) = y.try_extract_tensor::<f16>().expect("a half output");
            (
                shape,
                Elements::Float(data.iter().map(|v| f64::from(v.to_f32())).collect()),
            )
        }
        Some(TensorElementType::Int64) => {
            let (shape, data) = y.try_extract_tensor::<i64>().expect("an int64 output");
            (shape, Elements::Int(data.to_vec()))
        }
        other => panic!("no output of {other:?}"),
    };
    Values {
        dims: shape.to_vec(),
        data,
    }
}

fn write_case(environment: &Environment, files: &mut Generated, name: &str, c: &Spec) {
    let mut written = model(name, c, &c.nodes, &c.inits, c.opset, &[("Y", c.out)]);
    if let Some(initializer) = c.sparse {
        written = held_sparse(&written, initializer);
    }
    files.write(&format!("{name}.onnx"), &written);
    let mut lines = String::new();
    let mut feeds = Vec::new();
    let mut given = c.inits.clone();
    for (i, t) in &c.inputs {
        let values = t.fed();
        feeds.push((i.clone(), feed(t.ty, &t.dims, &values)));
        write_line(&mut lines, &format!("input {i}"), t.ty, &t.dims, &values);
        given.push((
            i.clone(),
            T {
                values: Some(values),
                ..t.clone()
            },
        ));
    }
    let y = if let Some(definition) = c.exact {
        definition(c, &given)
    } else if let Some(oracle) = &c.oracle {
        let nodes = oracle.nodes.as_ref().unwrap_or(&c.nodes);
        let inits = oracle.inits.as_ref().unwrap_or(&c.inits);
        let mut outputs = vec![("Y", oracle.out.unwrap_or(c.out))];
        for (_, output) in oracle.in_place.iter().filter(|(_, output)| *output != "Y") {
            outputs.push((output, FLOAT));
        }
        let opset = oracle.opset.unwrap_or(c.opset);
        let bytes = model(name, c, nodes, inits, opset, &outputs);
        // Optimized, the graph may become the operator it stands in for.
        let level = GraphOptimizationLevel::Disable;
        run(environment, level, &bytes, feeds, &oracle.in_place)
    } else {
        let level = GraphOptimizationLevel::All;
        run(environment, level, &written, feeds, &Vec::new())
    };
    write_line(&mut lines, "output", c.out, &y.dims, &y.data);
    files.write(&format!("{name}.txt"), lines);
}

fn main() {
    let here = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("usage: operators <conformance directory>"),
    );
    let dir = here.join("operators");
    let mut modules = Generated::new(dir.join("cases"));
    let mut files = Generated::new(dir.clone());
    let environment = onnxruntime();
    let mut untested = Vec::new();
    for family in families() {
        for (name, c) in &family.cases {
            write_case(&environment, &mut files, name, c);
        }
        let name = family.name;
        modules.write(&format!("{name}.wado"), cases_module(&family));
        for device in [Device::Pjrt, Device::WebGpu] {
            files.write(
                &format!("{name}_{}_test.wado", device.name()),
                device_tests(device, &family),
            );
        }
        let by_hand =
            std::fs::read_to_string(dir.join(format!("{name}_test.wado"))).unwrap_or_default();
        untested.extend(untested_by(&by_hand, &family));
    }
    modules.finish();
    files.finish();
    assert!(
        untested.is_empty(),
        "no test runs these on `CpuBackend`: {untested:?}"
    );
}

/// The cases of `family` that `tests`, its tests on `CpuBackend`, leave out.
fn untested_by(tests: &str, family: &Family) -> Vec<String> {
    family
        .cases
        .iter()
        .map(|(name, _)| name.clone())
        .filter(|name| !tests.contains(&format!("::<cases::{name}Case>(")))
        .collect()
}

const GENERATED: &str = "#![generated(by = \"loam-oracle-operators\")]\n";

/// The module of `family`: each case as an `OperatorCase`. Every model is a
/// `use` of one module, so a test file compiles Loam's runtime once for them
/// all.
fn cases_module(family: &Family) -> String {
    let mut out = format!(
        "{GENERATED}//! Each case of the family, over the module Loam generates from its model.

use {{ Backend, Budget, CpuBackend, Holds, RunError }} from \"wado-lang:loam\";
use {{ QMOE_LAYERS_EXPERT_BYTES }} from \"../../oracle.wado\";
use {{ Computed, Inputs, OperatorCase }} from \"../../operator_case.wado\";
"
    );
    for (name, c) in &family.cases {
        let mut inputs = String::new();
        let mut uploaded = String::new();
        for (at, (_, t)) in c.inputs.iter().enumerate() {
            let input = format!("&inputs.{}({at})", held_as(t.ty));
            write!(inputs, "{input}, ").expect("a String takes any write");
            write!(uploaded, "&cpu.upload({input}), ").expect("a String takes any write");
        }
        let model = match c.budget {
            Some(budget) => {
                format!(
                    "{name}Graph::Model::embedded(&mut backend, Budget::Bytes({budget})).unwrap()"
                )
            }
            None => format!("{name}Graph::Model::new({name}Graph::Params::embedded(&mut backend))"),
        };
        let output = held_as(c.out);
        let built = if c.is_counted {
            format!("        return {name}Case::computed(&mut cpu, &[inputs])[0].unwrap();")
        } else {
            format!(
                "        let params = {name}Graph::Params::embedded(&mut cpu);
        let output = {name}Graph::build(&mut cpu, {uploaded}&params);
        return Computed::{output}(cpu.download(&output));"
            )
        };
        write!(
            out,
            "
use {name}Graph from \"../{name}.onnx\" with {{ type: \"onnx\", generator: {{ module: \"wado-lang:loam\" }} }};

pub struct {name}Case {{}}

impl OperatorCase for {name}Case {{
    fn oracle() -> String {{
        return #include_str(\"../{name}.txt\");
    }}

    fn exact() -> bool {{
        return {exact};
    }}

    fn loops() -> bool {{
        return {loops};
    }}

    fn computed<affine Bk: Backend>(backend: &mut Bk, runs: &List<Inputs>) -> List<Result<Computed, RunError>> with _ {{
        let mut model = {model};
        let mut outputs: List<Result<Computed, RunError>> = [];
        for let inputs of &runs {{
            outputs.push({name}Graph::compute(&mut backend, {inputs}&mut model).map(&|t| Computed::{output}(t)));
        }}
        return outputs;
    }}

    fn built(cpu: &mut CpuBackend, inputs: &Inputs) -> Computed with _ {{
{built}
    }}
}}
",
            exact = c.rounds_nothing(),
            loops = c.nodes.iter().any(|n| n.op == "Loop"),
        )
        .expect("a String takes any write");
    }
    out
}

/// The function of `Inputs` and `Computed` for a tensor of element type `ty`.
fn held_as(ty: i32) -> &'static str {
    match ty {
        FLOAT => "floats",
        INT64 => "ints",
        other => panic!("no spelling for element type {other}"),
    }
}

/// The tests that hold `device` to every case of `family` its specification
/// settles, which `wado test --on` runs.
fn device_tests(device: Device, family: &Family) -> String {
    let device_name = device.name();
    let kind = family.name;
    let mut out = format!(
        "{GENERATED}//! Each case of the family the device's specification settles, against onnxruntime:
//!
//!     wado test -O0 --on \"wado run-{device_name}\" package-loam/tests/conformance/operators/{kind}_{device_name}_test.wado

use {{ agrees_on_{device_name} }} from \"../operator_case.wado\";
use cases from \"./cases/{kind}.wado\";
"
    );
    for (name, _) in family.cases.iter().filter(|(_, c)| c.settled_on(device)) {
        write!(
            out,
<<<<<<< HEAD
            "\n{TIME_LIMIT}test\"{name}\" {{\n    agrees_on_{device_name}::<cases::{name}Case>({tolerance});\n}}\n"
||||||| aa2e5b1e7c5c
            "\n{limit}test \"{name}\" {{\n    agrees_on_{device_name}::<cases::{name}Case>({tolerance});\n}}\n"
=======
            "\n{limit}test \"{name}\" {{\n    agrees_on_{device_name}::<cases::{name}Case>();\n}}\n"
>>>>>>> origin/main
        )
        .expect("a String takes any write");
    }
    out
}
