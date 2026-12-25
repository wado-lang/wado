//! Writes semantics/<case>.onnx under the directory it is given, one model per
//! case of ONNX's shape arithmetic over a length only the run knows, `N` = the
//! length of `X`. Beside each goes <case>.txt: what onnxruntime computes from
//! it at each of `LENGTHS`, a line each, which `semantics_test.wado` holds Loam
//! to. `M` holds 8 elements, so the second length runs past it.
//!
//!   mise run loam-oracle-semantics

use std::fmt::Write;
use std::path::PathBuf;

use loam_oracle::model::{
    Attr, Dim, FLOAT, Graph, INT32, INT64, Node, f32_tensor, model_proto, node, tensor_proto,
    value_info,
};
use loam_oracle::{js_number, onnxruntime, single_threaded};
use ort::value::{DynValue, Tensor, TensorElementType};

const LENGTHS: [i64; 2] = [3, 10];

/// The int64 constants the cases compute from, each a one-element list.
const CONSTANTS: [(&str, i64); 9] = [
    ("Zero", 0),
    ("One", 1),
    ("Two", 2),
    ("Eight", 8),
    ("MinusOne", -1),
    ("MinusTwo", -2),
    ("MinusNine", -9),
    ("MinusFar", -4_000_000_000),
    ("Big", 3_000_000_000),
];

/// The int64 constants `Range` reads, each a scalar as ONNX defines its operands.
const SCALARS: [(&str, i64); 6] = [
    ("ScalarZero", 0),
    ("ScalarOne", 1),
    ("ScalarTwo", 2),
    ("ScalarEight", 8),
    ("ScalarMinusOne", -1),
    ("ScalarMinusTwo", -2),
];

/// The graph inputs, with the extents each is fed at length `n`.
const INPUTS: [(&str, &[Dim]); 5] = [
    ("X", &[Dim::Param("N")]),
    ("M", &[Dim::Value(8)]),
    ("P", &[Dim::Param("N"), Dim::Value(4)]),
    ("I", &[Dim::Value(1), Dim::Value(2), Dim::Param("N")]),
    ("W", &[Dim::Value(3), Dim::Value(2), Dim::Value(2)]),
];

/// The extents of input `name` at length `n`, each element its index, which
/// `X` raises by 10.
fn feed(name: &str, n: i64) -> DynValue {
    let (_, dims) = INPUTS
        .iter()
        .find(|(i, _)| *i == name)
        .expect("a case must read a declared input");
    let shape: Vec<i64> = dims
        .iter()
        .map(|d| match d {
            Dim::Value(v) => *v,
            Dim::Param(_) => n,
        })
        .collect();
    let count =
        usize::try_from(shape.iter().product::<i64>()).expect("extents must be non-negative");
    let offset = if name == "X" { 10.0 } else { 0.0 };
    #[allow(clippy::cast_precision_loss)]
    let values: Vec<f32> = (0..count).map(|i| i as f32 + offset).collect();
    Tensor::from_array((shape, values))
        .expect("onnxruntime must hold the feed")
        .into()
}

#[allow(clippy::too_many_lines)]
fn cases() -> Vec<(&'static str, Vec<Node>)> {
    // `N` as a scalar: a scalar index gathers one element out of `S`, dropping the axis.
    let length = || node("Gather", &["S", "ScalarZero"], &["N"], &[]);
    let ints = |v: &[i64]| Attr::Ints(v.to_vec());
    let to = |t: i32| ("to", Attr::Int(i64::from(t)));
    let axis0 = ("axis", Attr::Int(0));
    let fill = f32_tensor("v", &[1], &[2.5]);
    vec![
        (
            "SliceToLength",
            vec![node("Slice", &["M", "Zero", "S"], &["SliceToLength"], &[])],
        ),
        (
            "SliceFromMinusLength",
            vec![
                node("Sub", &["Zero", "S"], &["MinusS"], &[]),
                node(
                    "Slice",
                    &["M", "MinusS", "Eight"],
                    &["SliceFromMinusLength"],
                    &[],
                ),
            ],
        ),
        (
            "SliceFromPastEnd",
            vec![
                node("Add", &["S", "Eight"], &["SPlusEight"], &[]),
                node(
                    "Slice",
                    &["M", "SPlusEight", "Eight"],
                    &["SliceFromPastEnd"],
                    &[],
                ),
            ],
        ),
        (
            "SliceBackFromLength",
            vec![node(
                "Slice",
                &["M", "S", "Zero", "Zero", "MinusOne"],
                &["SliceBackFromLength"],
                &[],
            )],
        ),
        (
            "SliceBackToFront",
            vec![node(
                "Slice",
                &["M", "S", "MinusNine", "Zero", "MinusOne"],
                &["SliceBackToFront"],
                &[],
            )],
        ),
        (
            "SliceByTwoToLength",
            vec![node(
                "Slice",
                &["M", "Zero", "S", "Zero", "Two"],
                &["SliceByTwoToLength"],
                &[],
            )],
        ),
        (
            "SliceDropLast",
            vec![
                node("Sub", &["S", "One"], &["SMinusOne"], &[]),
                node(
                    "Slice",
                    &["X", "Zero", "SMinusOne"],
                    &["SliceDropLast"],
                    &[],
                ),
            ],
        ),
        (
            "SliceLast",
            vec![node("Slice", &["X", "MinusOne", "S"], &["SliceLast"], &[])],
        ),
        (
            "SliceReversed",
            vec![node(
                "Slice",
                &["X", "MinusOne", "MinusFar", "Zero", "MinusOne"],
                &["SliceReversed"],
                &[],
            )],
        ),
        (
            "RangeToLength",
            vec![
                length(),
                node(
                    "Range",
                    &["ScalarZero", "N", "ScalarOne"],
                    &["RangeToLength"],
                    &[],
                ),
            ],
        ),
        (
            "RangeByTwoToLength",
            vec![
                length(),
                node(
                    "Range",
                    &["ScalarZero", "N", "ScalarTwo"],
                    &["RangeByTwoToLength"],
                    &[],
                ),
            ],
        ),
        (
            "RangeBackFromLength",
            vec![
                length(),
                node(
                    "Range",
                    &["N", "ScalarZero", "ScalarMinusOne"],
                    &["RangeBackFromLength"],
                    &[],
                ),
            ],
        ),
        (
            "RangeBackByTwo",
            vec![
                length(),
                node(
                    "Range",
                    &["N", "ScalarZero", "ScalarMinusTwo"],
                    &["RangeBackByTwo"],
                    &[],
                ),
            ],
        ),
        (
            "RangeByLength",
            vec![
                length(),
                node(
                    "Range",
                    &["ScalarZero", "ScalarEight", "N"],
                    &["RangeByLength"],
                    &[],
                ),
            ],
        ),
        (
            "RangeBackByLength",
            vec![
                length(),
                node("Sub", &["ScalarZero", "N"], &["MinusN"], &[]),
                node(
                    "Range",
                    &["ScalarEight", "ScalarZero", "MinusN"],
                    &["RangeBackByLength"],
                    &[],
                ),
            ],
        ),
        (
            "RangeToHalfLength",
            vec![
                length(),
                node("Div", &["N", "ScalarTwo"], &["HalfN"], &[]),
                node(
                    "Range",
                    &["ScalarZero", "HalfN", "ScalarOne"],
                    &["RangeToHalfLength"],
                    &[],
                ),
            ],
        ),
        (
            "CastWraps",
            vec![
                node("Cast", &["Big"], &["BigInt32"], &[to(INT32)]),
                node("Cast", &["BigInt32"], &["CastWraps"], &[to(INT64)]),
            ],
        ),
        (
            "CastWrapsLength",
            vec![
                node("Mul", &["S", "Big"], &["SBig"], &[]),
                node("Cast", &["SBig"], &["SBigInt32"], &[to(INT32)]),
                node("Cast", &["SBigInt32"], &["CastWrapsLength"], &[to(INT64)]),
            ],
        ),
        (
            "ReshapeKeepSplit",
            vec![
                node(
                    "Concat",
                    &["Zero", "Two", "MinusOne"],
                    &["KeepSplitShape"],
                    std::slice::from_ref(&axis0),
                ),
                node(
                    "Reshape",
                    &["P", "KeepSplitShape"],
                    &["ReshapeKeepSplit"],
                    &[],
                ),
            ],
        ),
        (
            "ReshapeFlat",
            vec![node("Reshape", &["P", "MinusOne"], &["ReshapeFlat"], &[])],
        ),
        (
            "MaxPoolOverLength",
            vec![node(
                "MaxPool",
                &["I"],
                &["MaxPoolOverLength"],
                &[("kernel_shape", ints(&[2])), ("strides", ints(&[2]))],
            )],
        ),
        (
            "MaxPoolCeilOverLength",
            vec![node(
                "MaxPool",
                &["I"],
                &["MaxPoolCeilOverLength"],
                &[
                    ("kernel_shape", ints(&[2])),
                    ("strides", ints(&[2])),
                    ("ceil_mode", Attr::Int(1)),
                ],
            )],
        ),
        (
            "MaxPoolSameOverLength",
            vec![node(
                "MaxPool",
                &["I"],
                &["MaxPoolSameOverLength"],
                &[
                    ("kernel_shape", ints(&[3])),
                    ("strides", ints(&[2])),
                    ("auto_pad", Attr::Str("SAME_UPPER".into())),
                ],
            )],
        ),
        (
            "ConvOverLength",
            vec![node(
                "Conv",
                &["I", "W"],
                &["ConvOverLength"],
                &[("pads", ints(&[1, 1])), ("strides", ints(&[2]))],
            )],
        ),
        (
            "SplitTailOfLength",
            vec![
                node("Sub", &["S", "One"], &["SMinusOne"], &[]),
                node(
                    "Concat",
                    &["One", "SMinusOne"],
                    &["Sizes"],
                    std::slice::from_ref(&axis0),
                ),
                node(
                    "Split",
                    &["X", "Sizes"],
                    &["Head", "SplitTailOfLength"],
                    &[],
                ),
            ],
        ),
        (
            "ConstantOfShapeOfLength",
            vec![
                node(
                    "Concat",
                    &["S", "Two"],
                    &["FilledShape"],
                    std::slice::from_ref(&axis0),
                ),
                node(
                    "ConstantOfShape",
                    &["FilledShape"],
                    &["ConstantOfShapeOfLength"],
                    &[("value", fill)],
                ),
            ],
        ),
        (
            "ReshapeRestFirst",
            vec![
                node(
                    "Concat",
                    &["MinusOne", "Two"],
                    &["RestFirstShape"],
                    &[axis0],
                ),
                node(
                    "Reshape",
                    &["P", "RestFirstShape"],
                    &["ReshapeRestFirst"],
                    &[],
                ),
            ],
        ),
        (
            "ReduceSumOverLength",
            vec![node(
                "ReduceSum",
                &["P", "Zero"],
                &["ReduceSumOverLength"],
                &[("keepdims", Attr::Int(0))],
            )],
        ),
        (
            "ReduceMeanOverLength",
            vec![node(
                "ReduceMean",
                &["P"],
                &["ReduceMeanOverLength"],
                &[("axes", ints(&[0])), ("keepdims", Attr::Int(0))],
            )],
        ),
        (
            "SoftmaxOverLength",
            vec![node(
                "Softmax",
                &["X"],
                &["SoftmaxOverLength"],
                &[("axis", Attr::Int(0))],
            )],
        ),
        (
            "MatMulOverLength",
            vec![node("MatMul", &["X", "P"], &["MatMulOverLength"], &[])],
        ),
        (
            "ConcatAlongLength",
            vec![node(
                "Concat",
                &["X", "X"],
                &["ConcatAlongLength"],
                &[("axis", Attr::Int(0))],
            )],
        ),
        (
            "GatherLast",
            vec![node(
                "Gather",
                &["X", "ScalarMinusOne"],
                &["GatherLast"],
                &[],
            )],
        ),
        (
            "ScatterLast",
            vec![
                node(
                    "ReduceMax",
                    &["W"],
                    &["Most"],
                    &[("keepdims", Attr::Int(0))],
                ),
                node(
                    "ScatterND",
                    &["X", "MinusOne", "Most"],
                    &["ScatterLast"],
                    &[],
                ),
            ],
        ),
        (
            "CumSumFromEnd",
            vec![node(
                "CumSum",
                &["P", "ScalarZero"],
                &["CumSumFromEnd"],
                &[("exclusive", Attr::Int(1)), ("reverse", Attr::Int(1))],
            )],
        ),
    ]
}

/// The model of case `name`, which reads `S = Shape(X)` first where its nodes do.
fn model(name: &str, nodes: &[Node]) -> Vec<u8> {
    let reads = |n: &str| nodes.iter().any(|node| node.inputs.iter().any(|i| i == n));
    let mut all = Vec::new();
    if reads("S") {
        all.push(node("Shape", &["X"], &["S"], &[]));
    }
    all.extend_from_slice(nodes);
    let last = nodes.last().expect("a case must hold a node");
    let elem_type = if ["Range", "Cast"].contains(&last.op.as_str()) {
        INT64
    } else {
        FLOAT
    };
    let constants = |list: &[(&str, i64)], dims: &[i64]| -> Vec<_> {
        list.iter()
            .filter(|(c, _)| reads(c))
            .map(|(c, v)| tensor_proto(c, INT64, dims, v.to_le_bytes().to_vec()))
            .collect()
    };
    let mut initializers = constants(&CONSTANTS, &[1]);
    initializers.extend(constants(&SCALARS, &[]));
    let inputs = INPUTS
        .iter()
        .filter(|(i, _)| all.iter().any(|n| n.inputs.iter().any(|x| x == i)))
        .map(|(i, dims)| value_info(i, FLOAT, Some(dims)))
        .collect();
    model_proto(
        Graph {
            name,
            nodes: &all,
            initializers,
            inputs,
            outputs: vec![value_info(name, elem_type, None)],
        },
        13,
        &[],
    )
}

fn main() {
    let here = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("usage: semantics <conformance directory>"),
    );
    let dir = here.join("semantics");
    std::fs::create_dir_all(&dir).expect("the semantics directory must be writable");
    let environment = onnxruntime();
    for (name, nodes) in cases() {
        let path = dir.join(format!("{name}.onnx"));
        std::fs::write(&path, model(name, &nodes)).expect("the model must be writable");
        let mut session = single_threaded(&environment)
            .commit_from_file(&path)
            .expect("onnxruntime must load the model");
        let inputs: Vec<String> = session
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();
        let mut lines = String::new();
        for n in LENGTHS {
            let feeds: Vec<(String, DynValue)> =
                inputs.iter().map(|i| (i.clone(), feed(i, n))).collect();
            let outputs = session.run(feeds).expect("onnxruntime must run the case");
            let out = &outputs[name];
            let (shape, data): (Vec<i64>, Vec<String>) = match out.dtype().tensor_type() {
                Some(TensorElementType::Int64) => {
                    let (shape, data) = out.try_extract_tensor::<i64>().expect("an int64 output");
                    (
                        shape.to_vec(),
                        data.iter().map(ToString::to_string).collect(),
                    )
                }
                Some(TensorElementType::Float32) => {
                    let (shape, data) = out.try_extract_tensor::<f32>().expect("a float output");
                    (
                        shape.to_vec(),
                        data.iter().map(|v| js_number(f64::from(*v))).collect(),
                    )
                }
                other => panic!("{name}: no spelling for an output of {other:?}"),
            };
            let extents: Vec<String> = shape.iter().map(ToString::to_string).collect();
            writeln!(
                lines,
                "N = {n}: extents [{}], data [{}]",
                extents.join(","),
                data.join(",")
            )
            .expect("a String takes any write");
        }
        std::fs::write(dir.join(format!("{name}.txt")), lines)
            .expect("the expectations must be writable");
    }
}
