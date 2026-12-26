//! The cases of the operators that compute each step of a sequence from the one
//! before it.

use loam_oracle::model::{
    Attr, BFLOAT16, Dim, FLOAT, FLOAT16, Graph, INT8, INT32, Node, UINT8, graph_proto, node,
    tensor_proto, value_info,
};
use loam_oracle::onnx::ValueInfoProto;

use super::contrib_attention::small;
use super::{Oracle, Spec, T, f, float, floats, halves, held_in, i, integers, ints, s, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    for op in ["RNN", "GRU", "LSTM"] {
        layers(op, add);
    }
    activations(add);
    variants(add);
    quantized(add);
    attending(add);
    scans(add);
}

/// How far a state quantized over a range that leaves out a row past its end
/// moves an output of the rows that go on.
const ENDED_ROW: f32 = 1e-4;

/// The steps, the batch, the input's size and the hidden size of every layer.
const SIZES: [i64; 4] = [4, 2, 3, 2];

/// What a layer's operands are called, in the order it takes them.
const OPERANDS: [&str; 8] = ["X", "W", "R", "B", "L", "H", "C", "P"];

/// The operands of `op` over `directions`: `X`, `W`, `R` and those `given`
/// names.
fn operands(op: &str, directions: i64, given: &str) -> Vec<(&'static str, T)> {
    let [steps, batch, input, hidden] = SIZES;
    let gates = match op {
        "RNN" => 1,
        "GRU" => 3,
        _ => 4,
    } * hidden;
    OPERANDS
        .iter()
        .filter(|name| "XWR".contains(**name) || given.contains(**name))
        .map(|name| {
            let tensor = match *name {
                "X" => float(&[steps, batch, input]),
                "W" => small(&[directions, gates, input]),
                "R" => small(&[directions, gates, hidden]),
                "B" => small(&[directions, 2 * gates]),
                "L" => integers(INT32, &[batch], &[2, 4]),
                "P" => small(&[directions, 3 * hidden]),
                _ => small(&[directions, batch, hidden]),
            };
            (*name, tensor)
        })
        .collect()
}

/// The node of `op` over what `given` names besides `X`, `W` and `R`, whose
/// output `output` is `Y`.
fn step(op: &str, given: &str, attrs: &[(&str, Attr)], output: usize) -> Node {
    let taken = if op == "LSTM" { 8 } else { 6 };
    let inputs: Vec<&str> = OPERANDS[..taken]
        .iter()
        .map(|name| {
            if "XWR".contains(name) || given.contains(name) {
                *name
            } else {
                ""
            }
        })
        .collect();
    let mut outputs = vec![""; output];
    outputs.push("Y");
    let mut all = vec![("hidden_size", i(SIZES[3]))];
    all.extend_from_slice(attrs);
    node(op, &inputs, &outputs, &all)
}

/// A layer of `op` fed `X`, its other operands initializers.
fn layer(op: &str, directions: i64, given: &str, attrs: &[(&str, Attr)], output: usize) -> Spec {
    let tensors = operands(op, directions, given);
    Spec::new(&tensors[..1], vec![step(op, given, attrs, output)])
        .inits(&tensors[1..])
        .opset(14)
}

fn direction(name: &str) -> (&'static str, Attr) {
    ("direction", s(name))
}

fn layers(op: &str, add: &mut impl FnMut(&str, Spec)) {
    let states = if op == "LSTM" { "HC" } else { "H" };
    let all = format!("B{states}");
    let both = [direction("bidirectional")];
    add(op, layer(op, 1, &all, &[], 0));
    add(&format!("{op}Bare"), layer(op, 1, "", &[], 0));
    add(
        &format!("{op}Reverse"),
        layer(op, 1, &all, &[direction("reverse")], 0),
    );
    add(&format!("{op}Bidirectional"), layer(op, 2, &all, &both, 0));
    let lengths = format!("L{all}");
    add(&format!("{op}Lengths"), layer(op, 2, &lengths, &both, 0));
    for (output, state) in (1..).zip(states.chars()) {
        add(
            &format!("{op}Last{state}"),
            layer(op, 2, &all, &both, output),
        );
        add(
            &format!("{op}LengthsLast{state}"),
            layer(op, 2, &lengths, &both, output),
        );
    }
    add(
        &format!("{op}Clip"),
        layer(op, 1, &all, &[("clip", f(0.25))], 0),
    );
    for (output, name) in [(0, ""), (1, "LastH")] {
        add(
            &format!("{op}Batchwise{name}"),
            batchwise(op, states, output),
        );
    }
    add(&format!("{op}Half"), narrow(op, &all, FLOAT16));
    add(&format!("{op}Bfloat16"), narrow(op, &all, BFLOAT16));
}

/// The layer whose tensors lead with the batch, which onnxruntime computes with
/// the sequence leading.
fn batchwise(op: &str, states: &str, output: usize) -> Spec {
    let given = format!("B{states}");
    let both = direction("bidirectional");
    let turned =
        |of: &str, to: &str, perm: &[i64]| node("Transpose", &[of], &[to], &[("perm", ints(perm))]);
    let swapped: Vec<(&str, T)> = operands(op, 2, &given)
        .into_iter()
        .map(|(name, mut t)| {
            if "XHC".contains(name) {
                t.dims.swap(0, 1);
            }
            (name, t)
        })
        .collect();
    let mut inner = step(op, &given, std::slice::from_ref(&both), output);
    let mut nodes = Vec::new();
    for name in &mut inner.inputs {
        if !name.is_empty() && "XHC".contains(name.as_str()) {
            let led = format!("{name}T");
            nodes.push(turned(name, &led, &[1, 0, 2]));
            *name = led;
        }
    }
    inner.outputs[output] = "YT".to_string();
    nodes.push(inner);
    let perm: &[i64] = if output == 0 {
        &[2, 0, 1, 3]
    } else {
        &[1, 0, 2]
    };
    nodes.push(turned("YT", "Y", perm));
    Spec::new(
        &swapped[..1],
        vec![step(op, &given, &[both, ("layout", i(1))], output)],
    )
    .inits(&swapped[1..])
    .opset(14)
    .by(&[], nodes)
}

/// The layer over `element`, which onnxruntime computes in f32.
fn narrow(op: &str, given: &str, element: i32) -> Spec {
    let case = Spec::new(&operands(op, 1, given), vec![step(op, given, &[], 0)]).opset(14);
    let mut wide = step(op, given, &[], 0);
    for name in &mut wide.inputs {
        if !name.is_empty() {
            *name = format!("W{name}");
        }
    }
    wide.outputs[0] = "M".to_string();
    held_in(
        case,
        |_| element,
        &[],
        &[
            wide,
            node("Cast", &["M"], &["MH"], &[to(element)]),
            node("Cast", &["MH"], &["Y"], &[to(FLOAT)]),
        ],
    )
}

fn names(list: &[&str]) -> (&'static str, Attr) {
    (
        "activations",
        Attr::Strs(list.iter().map(ToString::to_string).collect()),
    )
}

fn activations(add: &mut impl FnMut(&str, Spec)) {
    let alpha = |v: &[f64]| ("activation_alpha", Attr::Floats(v.to_vec()));
    let beta = |v: &[f64]| ("activation_beta", Attr::Floats(v.to_vec()));
    for name in [
        "Relu",
        "Sigmoid",
        "LeakyRelu",
        "ThresholdedRelu",
        "HardSigmoid",
        "Elu",
        "Softsign",
        "Softplus",
    ] {
        add(
            &format!("RNN_{name}"),
            layer("RNN", 1, "BH", &[names(&[name])], 0),
        );
    }
    for name in [
        "Affine",
        "LeakyRelu",
        "ThresholdedRelu",
        "ScaledTanh",
        "HardSigmoid",
        "Elu",
    ] {
        let attrs = [names(&[name]), alpha(&[0.375]), beta(&[0.75])];
        add(
            &format!("RNN_{name}Given"),
            layer("RNN", 1, "BH", &attrs, 0),
        );
    }
    let mixed = [
        direction("bidirectional"),
        names(&["HardSigmoid", "LeakyRelu", "Sigmoid", "ScaledTanh"]),
        alpha(&[0.3, 0.1, 1.2]),
        beta(&[0.4, 0.9]),
    ];
    add("GRUActivations", layer("GRU", 2, "BH", &mixed, 0));
    let three = [
        names(&["HardSigmoid", "Softsign", "Elu"]),
        alpha(&[0.3, 0.7]),
        beta(&[0.4]),
    ];
    add("LSTMActivations", layer("LSTM", 1, "BHC", &three, 0));
}

fn variants(add: &mut impl FnMut(&str, Spec)) {
    let linear = ("linear_before_reset", i(1));
    let clip = ("clip", f(0.25));
    add(
        "GRULinear",
        layer("GRU", 1, "BH", std::slice::from_ref(&linear), 0),
    );
    add("GRULinearBare", layer("GRU", 1, "", &[linear], 0));
    add("GRUBefore14", layer("GRU", 1, "BH", &[], 0).opset(7));
    // The list ONNX states as the default whatever the direction.
    let stated = [names(&["Tanh", "Tanh"])];
    add("RNNStatedDefault", layer("RNN", 1, "BH", &stated, 0));
    let peeping = |attrs: &[(&str, Attr)], output: usize| layer("LSTM", 1, "BHCP", attrs, output);
    add("LSTMPeepholes", peeping(&[], 0));
    add("LSTMPeepholesCell", peeping(&[], 2));
    add("LSTMPeepholesClip", peeping(std::slice::from_ref(&clip), 0));
    let coupled = ("input_forget", i(1));
    add("LSTMCoupled", peeping(std::slice::from_ref(&coupled), 0));
    add("LSTMCoupledClip", peeping(&[coupled, clip], 2));
}

/// `op`, an LSTM of onnxruntime's own, which takes `more` after what an `LSTM`
/// takes. An operand of the `LSTM`'s that `more` names is the one it holds.
fn extended(
    op: &str,
    directions: i64,
    given: &str,
    more: &[(&'static str, T)],
    attrs: &[(&str, Attr)],
    output: usize,
) -> Spec {
    let mut case = layer("LSTM", directions, given, attrs, output);
    let [only] = case.nodes.as_mut_slice() else {
        unreachable!("a layer is one node")
    };
    only.op = format!("com.microsoft.{op}");
    for (name, tensor) in more {
        let mut held = case.inputs.iter_mut().chain(&mut case.inits);
        if let Some((_, held)) = held.find(|(n, _)| n == name) {
            *held = tensor.clone();
            continue;
        }
        only.inputs.push((*name).to_string());
        case.inits.push(((*name).to_string(), tensor.clone()));
    }
    case.microsoft()
}

fn quantized(add: &mut impl FnMut(&str, Spec)) {
    let [steps, batch, input, hidden] = SIZES;
    // No element lies halfway between two the quantization holds.
    let uneven = |dims: &[i64], unit: f64| {
        let elements: Vec<f64> = halves(super::count(dims))
            .iter()
            .map(|v| (v + 0.13) * unit)
            .collect();
        floats(dims, &elements)
    };
    // Weights of 7 bits: onnxruntime's kernel for a processor without VNNI
    // saturates a sum of two products of int8's whole range.
    let weight = |element: i32, dims: &[i64]| {
        let least = if element == INT8 { -64 } else { 64 };
        let elements: Vec<i64> = (0..dims.iter().product::<i64>())
            .map(|k| k * 67 % 128 + least)
            .collect();
        integers(element, dims, &elements)
    };
    let operands = |element: i32, directions: i64, columns: i64, zero: i64| {
        let dims = if columns == 1 {
            vec![directions]
        } else {
            vec![directions, columns]
        };
        let count = directions * columns;
        let scales = |unit: f64| {
            let v: Vec<f64> = (0..count).map(|k| (k + 3) as f64 * unit).collect();
            floats(&dims, &v)
        };
        let zeros = integers(element, &dims, &vec![zero; count as usize]);
        [
            ("X", uneven(&[steps, batch, input], 1.0)),
            ("H", uneven(&[directions, batch, hidden], 0.17)),
            ("W", weight(element, &[directions, input, 4 * hidden])),
            ("R", weight(element, &[directions, hidden, 4 * hidden])),
            ("WS", scales(0.0009)),
            ("WZ", zeros.clone()),
            ("RS", scales(0.0007)),
            ("RZ", zeros),
        ]
    };
    let op = "DynamicQuantizeLSTM";
    let bytes = |zero: i64| extended(op, 1, "BHC", &operands(UINT8, 1, 1, zero), &[], 0);
    add(op, bytes(0));
    let signed = extended(op, 1, "BHC", &operands(INT8, 1, 1, 0), &[], 0);
    // onnxruntime takes no zero point but 0, which the same weights in int8 have.
    let mut centered = bytes(128);
    centered.oracle = Some(Oracle {
        inits: Some(signed.inits.clone()),
        ..Oracle::default()
    });
    add("DynamicQuantizeLSTMCentered", centered);
    add("DynamicQuantizeLSTMSigned", signed);
    let both = [direction("bidirectional")];
    let two_way =
        |given: &str, output| extended(op, 2, given, &operands(UINT8, 2, 1, 0), &both, output);
    for (output, name) in [(0, ""), (1, "LastH"), (2, "LastC")] {
        add(
            &format!("DynamicQuantizeLSTMBidirectional{name}"),
            two_way("BHC", output),
        );
    }
    // onnxruntime quantizes the state of a row that has just ended with the
    // rows that go on. Loam leaves it out of the range, as it is of no use.
    add(
        "DynamicQuantizeLSTMLengths",
        two_way("BLHC", 0).summed_within(ENDED_ROW),
    );
    add(
        "DynamicQuantizeLSTMByColumn",
        extended(op, 1, "BHCP", &operands(INT8, 1, 4 * hidden, 0), &[], 0),
    );
}

fn attending(add: &mut impl FnMut(&str, Spec)) {
    let [_, batch, input, hidden] = SIZES;
    let (depth, size) = (3, 4);
    let operands = |directions: i64, width: Option<i64>, lengths: bool| {
        let attention = width.unwrap_or(depth);
        let mut all = vec![
            ("W", small(&[directions, 4 * hidden, input + attention])),
            ("QW", small(&[directions, hidden, size])),
            ("MW", small(&[directions, depth, size])),
            ("V", small(&[directions, size])),
            ("M", small(&[batch, 5, depth])),
        ];
        if lengths {
            all.push(("ML", integers(INT32, &[batch], &[2, 5])));
        }
        if let Some(width) = width {
            all.push(("AW", small(&[directions, depth + hidden, width])));
        }
        all
    };
    let op = "AttnLSTM";
    let both = [direction("bidirectional")];
    add(
        "AttnLSTM",
        extended(op, 1, "BHC", &operands(1, Some(2), true), &[], 0),
    );
    add(
        "AttnLSTMBidirectional",
        extended(op, 2, "BLHC", &operands(2, Some(2), true), &both, 0),
    );
    add(
        "AttnLSTMReverseLastC",
        extended(
            op,
            1,
            "BHC",
            &operands(1, Some(2), true),
            &[direction("reverse")],
            2,
        ),
    );
    add(
        "AttnLSTMOfContext",
        extended(op, 1, "BHC", &operands(1, None, false), &[], 0),
    );
}

/// A scan's body: `nodes` over the state `s` and the slices `a` and `b`, giving
/// the state `t` and the slices `p` and `q`, as many of each as the counts say.
fn body(states: usize, slices: usize, stacks: usize, nodes: &[Node]) -> (&'static str, Attr) {
    let named = |names: &[&str]| -> Vec<_> {
        names
            .iter()
            .map(|n| value_info(n, FLOAT, Some(&[Dim::Value(2)])))
            .collect()
    };
    let inputs = [&["s"][..states], &["a", "b"][..slices]].concat();
    let outputs = [&["t"][..states], &["p", "q"][..stacks]].concat();
    (
        "body",
        region("step", nodes, named(&inputs), named(&outputs)),
    )
}

fn region(
    name: &str,
    nodes: &[Node],
    inputs: Vec<ValueInfoProto>,
    outputs: Vec<ValueInfoProto>,
) -> Attr {
    Attr::Graph(Box::new(graph_proto(Graph {
        name,
        nodes,
        initializers: Vec::new(),
        inputs,
        outputs,
    })))
}

fn scans(add: &mut impl FnMut(&str, Spec)) {
    let fed = |dims: &[i64]| vec![("S", floats(&[2], &[0.5, -1.0])), ("A", float(dims))];
    let sums = [
        node("Mul", &["s", "a"], &["m"], &[]),
        node("Add", &["m", "a"], &["t"], &[]),
        node("Sub", &["t", "s"], &["p"], &[]),
    ];
    let scan = |inputs: &[(&str, T)], outputs: &[&str], attrs: &[(&str, Attr)]| {
        let names: Vec<&str> = inputs.iter().map(|(n, _)| *n).collect();
        Spec::new(inputs, vec![node("Scan", &names, outputs, attrs)]).opset(16)
    };
    let one_sequence = ("num_scan_inputs", i(1));
    let summing = [one_sequence.clone(), body(1, 1, 1, &sums)];
    add("ScanStacked", scan(&fed(&[4, 2]), &["F", "Y"], &summing));
    add("ScanState", scan(&fed(&[4, 2]), &["Y", "Z"], &summing));
    let turned = |name: &'static str, v: i64| (name, ints(&[v]));
    let with = |extra: &[(&'static str, Attr)]| [&summing[..], extra].concat();
    add(
        "ScanFromEnd",
        scan(
            &fed(&[4, 2]),
            &["F", "Y"],
            &with(&[turned("scan_input_directions", 1)]),
        ),
    );
    add(
        "ScanStackedFromEnd",
        scan(
            &fed(&[4, 2]),
            &["F", "Y"],
            &with(&[turned("scan_output_directions", 1)]),
        ),
    );
    add(
        "ScanAlongLast",
        scan(
            &fed(&[2, 4]),
            &["F", "Y"],
            &with(&[turned("scan_input_axes", -1), turned("scan_output_axes", 1)]),
        ),
    );
    let two = [
        node("Mul", &["a", "b"], &["p"], &[]),
        node("Sub", &["b", "a"], &["q"], &[]),
    ];
    add(
        "ScanStateless",
        scan(
            &[("A", float(&[3, 2])), ("B", small(&[3, 2]))],
            &["Z", "Y"],
            &[("num_scan_inputs", i(2)), body(0, 2, 2, &two)],
        ),
    );
    // The step reads a tensor of the graph around it, through an operator that
    // is a function.
    let reading = [
        node("Mul", &["s", "K"], &["m"], &[]),
        node("HardSwish", &["m"], &["w"], &[]),
        node("Add", &["w", "a"], &["t"], &[]),
        node("Identity", &["t"], &["p"], &[]),
    ];
    let mut outer = scan(
        &fed(&[4, 2]),
        &["F", "Y"],
        &[one_sequence.clone(), body(1, 1, 1, &reading)],
    );
    outer
        .inputs
        .push(("K".to_string(), floats(&[2], &[1.5, -0.75])));
    add("ScanOfOuter", outer);
    let weighing = [
        node("Mul", &["a", "W"], &["m"], &[]),
        node("Add", &["m", "s"], &["t"], &[]),
        node("Identity", &["t"], &["p"], &[]),
    ];
    let mut weighed = body(1, 1, 1, &weighing);
    if let Attr::Graph(step) = &mut weighed.1 {
        let raw = [1.5f32, -0.75].iter().flat_map(|v| v.to_le_bytes());
        let weight = tensor_proto("W", FLOAT, &[2], raw.collect());
        step.initializer.push(weight);
    }
    add(
        "ScanWeighted",
        scan(&fed(&[4, 2]), &["F", "Y"], &[one_sequence, weighed]),
    );
    add("ScanChoosing", choosing());
}

/// A step that runs one of two graphs by its slice's sum.
fn choosing() -> Spec {
    let branch = |name: &str, op: &str| {
        let chosen = value_info("c", FLOAT, Some(&[Dim::Value(2)]));
        let nodes = [node(op, &["s", "a"], &["c"], &[])];
        region(name, &nodes, Vec::new(), vec![chosen])
    };
    let nodes = [
        node("ReduceSum", &["a"], &["r"], &[("keepdims", i(0))]),
        node("Sub", &["r", "r"], &["z"], &[]),
        node("Greater", &["r", "z"], &["g"], &[]),
        node(
            "If",
            &["g"],
            &["t"],
            &[
                ("then_branch", branch("then", "Add")),
                ("else_branch", branch("else", "Sub")),
            ],
        ),
        node("Identity", &["t"], &["p"], &[]),
    ];
    let inputs = [("S", floats(&[2], &[0.5, -1.0])), ("A", float(&[4, 2]))];
    let attrs = [("num_scan_inputs", i(1)), body(1, 1, 1, &nodes)];
    Spec::new(
        &inputs,
        vec![node("Scan", &["S", "A"], &["F", "Y"], &attrs)],
    )
    .opset(16)
}
