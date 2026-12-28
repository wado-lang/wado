//! The cases of onnxruntime's mixtures of experts, over float weights and past
//! the kernel of the quantized one.

use loam_oracle::model::{Attr, BOOL, Node, UINT8, node};

use super::block_product::greatest;
use super::contrib_attention::small;
use super::{
    Oracle, Spec, T, bytes, count, defined, f, float, floats, i, int64, integers, ints, named, one,
    s, to,
};

const EXPERTS: i64 = 4;
const HIDDEN: i64 = 3;
const INNER: i64 = 5;
/// The hidden and the inner width of a quantized mixture, one block.
const WIDE: i64 = 16;

/// `MoE` over 6 tokens in the shape `dims`, each expert's first weight of
/// `rows`, with the ones `optional` names of its biases `B1`, `B2` and `B3` and
/// its third weight `W3`.
fn mixed(dims: &[i64], rows: i64, optional: &[&str], attrs: &[(&str, Attr)]) -> Spec {
    // Logits apart from one another in each row.
    let logits: Vec<f64> = (0..24)
        .map(|at| f64::from(at * 5 % 24) / 8.0 - 1.5)
        .collect();
    let weights = [
        ("W1", small(&[EXPERTS, rows, HIDDEN])),
        ("B1", small(&[EXPERTS, rows])),
        ("W2", small(&[EXPERTS, HIDDEN, INNER])),
        ("B2", small(&[EXPERTS, HIDDEN])),
        ("W3", small(&[EXPERTS, INNER, HIDDEN])),
        ("B3", small(&[EXPERTS, INNER])),
    ];
    let is_given = |name: &str| ["W1", "W2"].contains(&name) || optional.contains(&name);
    let mut operands = vec!["A", "R"];
    operands.extend(
        weights
            .iter()
            .map(|(n, _)| if is_given(n) { *n } else { "" }),
    );
    while operands.last() == Some(&"") {
        operands.pop();
    }
    let held: Vec<(&str, T)> = weights
        .iter()
        .filter(|(n, _)| is_given(n))
        .cloned()
        .collect();
    Spec::new(
        &[("A", float(dims)), ("R", floats(&[6, EXPERTS], &logits))],
        one("com.microsoft.MoE", &operands, attrs),
    )
    .inits(&held)
    .microsoft()
}

/// `by_nodes`, over float weights.
fn by_definition(given: Spec, middle: Vec<Node>) -> Spec {
    by_nodes(given, INNER, &[], middle)
}

/// `given`, of 2 experts a token and a first bias alone, which onnxruntime runs
/// by what its documentation says, over `weights`: `middle` computes `M`, the
/// `inner` values an expert's second product reads, from `U`, its first.
fn by_nodes(given: Spec, inner: i64, weights: &[(&str, T)], middle: Vec<Node>) -> Spec {
    let across = [("perm", ints(&[0, 2, 1]))];
    let mut nodes = vec![
        node("Transpose", &["W1"], &["T1"], &across),
        node("MatMul", &["A", "T1"], &["P1"], &[]),
        node("Unsqueeze", &["B1", "ONE"], &["E1"], &[]),
        node("Add", &["P1", "E1"], &["U"], &[]),
    ];
    nodes.extend(middle);
    nodes.extend([
        node("Transpose", &["W2"], &["T2"], &across),
        node("MatMul", &["M", "T2"], &["P2"], &[]),
    ]);
    nodes.extend(greatest("R", "PICKED", "PICKS"));
    nodes.extend([
        node("Cast", &["PICKS"], &["PB"], &[to(BOOL)]),
        node("Where", &["PB", "R", "LOW"], &["RM"], &[]),
        node("Softmax", &["RM"], &["G"], &[("axis", i(-1))]),
        node("Transpose", &["G"], &["GT"], &[("perm", ints(&[1, 0]))]),
        node("Unsqueeze", &["GT", "LAST"], &["GU"], &[]),
        node("Mul", &["P2", "GU"], &["GP"], &[]),
        node("ReduceSum", &["GP", "ZERO"], &["Y"], &[("keepdims", i(0))]),
    ]);
    let constants = [
        ("PICKED", int64(&[1], &[2])),
        ("EACH", int64(&[2], &[inner, inner])),
        ("ZERO", int64(&[1], &[0])),
        ("ONE", int64(&[1], &[1])),
        ("LAST", int64(&[1], &[-1])),
        ("LOW", floats(&[], &[-1e9])),
        ("LIMIT", floats(&[], &[0.25])),
        ("LEAST", floats(&[], &[-0.25])),
        ("ALPHA", floats(&[], &[1.5])),
        ("BETA", floats(&[], &[0.5])),
    ];
    given.by(&[weights, &constants].concat(), nodes)
}

/// How a case of `QMoE` packs its weights: the bits of each product's codes,
/// whether a scale is of a block, and whether zero points are given.
#[derive(Clone, Copy)]
struct Codes {
    bits: [i64; 3],
    blocks: bool,
    zeros: bool,
}

/// The floats that `codes` of `bits` stand for, one block to a row.
fn reals_of(codes: &T, scales: &T, zeros: Option<&T>, bits: i64) -> T {
    let at = |t: &T, row: i64, k: i64| -> i64 {
        let given = t.fed();
        let bytes = given.ints();
        let width = t.dims.last().expect("codes have rows");
        (0..bits)
            .map(|b| {
                let bit = k * bits + b;
                let byte = usize::try_from(row * width + bit / 8).expect("a place");
                (bytes[byte] >> (bit % 8) & 1) << b
            })
            .sum()
    };
    let rows = codes.dims[1];
    let steps = scales.fed();
    let mut values = Vec::new();
    for row in 0..EXPERTS * rows {
        let zero = zeros.map_or(1 << (bits - 1), |z| {
            if z.dims.len() == 3 {
                at(z, row, 0)
            } else {
                at(z, row / rows, row % rows)
            }
        });
        let step = steps.floats()[usize::try_from(row).expect("a row")];
        values.extend((0..WIDE).map(|k| (at(codes, row, k) - zero) as f64 * step));
    }
    floats(&[EXPERTS, rows, WIDE], &values)
}

/// `QMoE` over 6 tokens, each expert's first weight of `rows`, with the ones
/// `optional` names of its biases `B1` and `B2`, its third product `C3` and the
/// weights of its routing `RW`, and the floats its codes stand for.
fn coded(
    rows: i64,
    codes: Codes,
    optional: &[&str],
    attrs: &[(&str, Attr)],
) -> (Spec, Vec<(&'static str, T)>) {
    let given = |name: &str| optional.contains(&name);
    let mut inits: Vec<(&str, T)> = Vec::new();
    let mut reals = Vec::new();
    let mut operands = vec!["A", "R"];
    let mut points = vec![];
    for (k, (names, out)) in [
        (["C1", "S1", "B1", "Z1", "W1"], rows),
        (["C2", "S2", "B2", "Z2", "W2"], WIDE),
        (["C3", "S3", "B3", "Z3", "W3"], WIDE),
    ]
    .into_iter()
    .enumerate()
    {
        let [weight, scale, bias, point, real] = names;
        if k == 2 && !given(weight) {
            operands.extend(["", "", ""]);
            points.push("");
            continue;
        }
        let bits = codes.bits[k];
        let packed = bytes(&[EXPERTS, out, WIDE * bits / 8], k + 1);
        let scale_dims: &[i64] = if codes.blocks {
            &[EXPERTS, out, 1]
        } else {
            &[EXPERTS, out]
        };
        let steps: Vec<f64> = (0..count(scale_dims))
            .map(|at| (at % 5 + 1) as f64 / f64::from(1u32 << (bits + 2)))
            .collect();
        let steps = floats(scale_dims, &steps);
        let zeros = codes.zeros.then(|| {
            if codes.blocks {
                // A zero point is the low bits of a byte, and the rest are padding.
                let low: Vec<i64> = (0..count(scale_dims))
                    .map(|at| (at * 7 % (1 << bits)) as i64)
                    .collect();
                integers(UINT8, &[EXPERTS, out, 1], &low)
            } else {
                bytes(&[EXPERTS, (out * bits + 7) / 8], k + 7)
            }
        });
        reals.push((real, reals_of(&packed, &steps, zeros.as_ref(), bits)));
        inits.extend([(weight, packed), (scale, steps)]);
        operands.extend([weight, scale]);
        operands.push(if given(bias) { bias } else { "" });
        if given(bias) {
            inits.push((bias, small(&[EXPERTS, out])));
        }
        points.push(if zeros.is_some() { point } else { "" });
        inits.extend(zeros.map(|z| (point, z)));
    }
    operands.extend(points);
    if given("RW") {
        operands.push("RW");
        let shares: Vec<f64> = (0..24)
            .map(|at| f64::from(at * 7 % 24 + 1) / 32.0)
            .collect();
        inits.push(("RW", floats(&[6, EXPERTS], &shares)));
    }
    while operands.last() == Some(&"") {
        operands.pop();
    }
    let logits: Vec<f64> = (0..24)
        .map(|at| f64::from(at * 5 % 24) / 8.0 - 1.5)
        .collect();
    let mut stated = vec![("k", i(2)), ("expert_weight_bits", i(codes.bits[0]))];
    if codes.blocks {
        stated.push(("block_size", i(WIDE)));
    }
    for (k, name) in [(1, "fc2_expert_weight_bits"), (2, "fc3_expert_weight_bits")] {
        if codes.bits[k] != codes.bits[0] {
            stated.push((name, i(codes.bits[k])));
        }
    }
    stated.extend(attrs.iter().cloned());
    let spec = Spec::new(
        &[
            ("A", float(&[6, WIDE])),
            ("R", floats(&[6, EXPERTS], &logits)),
        ],
        one("com.microsoft.QMoE", &operands, &stated),
    )
    .inits(&inits)
    .microsoft();
    (spec, reals)
}

/// The node that splits `U` into its halves `L` and `H`.
fn halves() -> Node {
    node("Split", &["U", "EACH"], &["L", "H"], &[("axis", i(-1))])
}

/// The nodes of a `SwiGLU` of the gate `gate` and `gated`, which write `M`. The
/// limit is on the activated gate where `after`.
fn swiglu(gate: &str, gated: &str, after: bool) -> Vec<Node> {
    let [read, activated] = if after { [gate, "SW"] } else { ["GL", "AC"] };
    let mut nodes = Vec::new();
    if !after {
        nodes.push(node("Min", &[gate, "LIMIT"], &["GL"], &[]));
    }
    nodes.extend([
        node("Mul", &[read, "ALPHA"], &["SA"], &[]),
        node("Sigmoid", &["SA"], &["SG"], &[]),
        node("Mul", &[read, "SG"], &[activated], &[]),
    ]);
    if after {
        nodes.push(node("Min", &["SW", "LIMIT"], &["AC"], &[]));
    }
    nodes.extend([
        node("Clip", &[gated, "LEAST", "LIMIT"], &["UL"], &[]),
        node("Add", &["UL", "BETA"], &["UB"], &[]),
        node("Mul", &["AC", "UB"], &["M"], &[]),
    ]);
    nodes
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let tokens = [6, HIDDEN];
    let two = ("k", i(2));
    add("MoE", mixed(&[2, 3, HIDDEN], INNER, &[], &[]));
    for (name, kind) in [("Gelu", "gelu"), ("Silu", "silu"), ("Identity", "identity")] {
        let attrs = [two.clone(), ("activation_type", s(kind))];
        let biases = ["B1", "B2"];
        add(
            &format!("MoE{name}"),
            mixed(&tokens, INNER, &biases, &attrs),
        );
    }
    let normalized = [two.clone(), ("normalize_routing_weights", i(1))];
    add("MoENormalized", mixed(&tokens, INNER, &["B1"], &normalized));

    let gated = |kind: &str, fusion: i64| {
        [
            two.clone(),
            ("activation_type", s(kind)),
            ("swiglu_fusion", i(fusion)),
            ("normalize_routing_weights", i(1)),
        ]
    };
    let limited = [
        ("activation_alpha", f(1.5)),
        ("activation_beta", f(0.5)),
        ("swiglu_limit", f(0.25)),
    ];
    let wide = 2 * INNER;
    add(
        "MoESwigluDefaults",
        mixed(&tokens, wide, &["B1"], &gated("swiglu", 1)),
    );
    let attrs = [&gated("swiglu", 1)[..], &limited].concat();
    let interleaved = mixed(&tokens, wide, &["B1", "B2"], &attrs);
    add("MoESwiglu", interleaved.clone());
    // onnxruntime rounds an `MoE` of halves along the way, so it runs this one in
    // f32 and rounds it once.
    let half = Spec {
        inputs: [interleaved.inputs, interleaved.inits].concat(),
        inits: Vec::new(),
        ..interleaved
    };
    let wide_operands = ["WA", "WR", "WW1", "WB1", "WW2", "WB2"];
    let widened = node("com.microsoft.MoE", &wide_operands, &["M"], &attrs);
    add("MoESwigluHalf", defined(half, true, &[], &[widened]));

    // onnxruntime computes the rest on CUDA alone.
    for (name, after) in [("Beside", false), ("LimitAfter", true)] {
        let mut attrs = [&gated("swiglu", 2)[..], &limited].concat();
        attrs.push(("swiglu_limit_after_activation", i(after.into())));
        let mut nodes = vec![halves()];
        nodes.extend(swiglu("L", "H", after));
        add(
            &format!("MoESwiglu{name}"),
            by_definition(mixed(&tokens, wide, &["B1"], &attrs), nodes),
        );
    }
    let mut apart = third_product();
    apart.extend(swiglu("U", "UP", false));
    let attrs = [&gated("swiglu", 0)[..], &limited].concat();
    let unfused = mixed(&tokens, INNER, &["B1", "W3", "B3"], &attrs);
    add("MoESwigluApart", by_definition(unfused, apart));
    add(
        "MoEGeglu",
        by_definition(
            mixed(&tokens, wide, &["B1"], &gated("geglu", 2)),
            vec![
                halves(),
                node("Gelu", &["L"], &["GG"], &[("approximate", s("tanh"))]),
                node("Mul", &["GG", "H"], &["M"], &[]),
            ],
        )
        .opset(20),
    );
    add(
        "MoERelu2",
        by_definition(
            mixed(&tokens, INNER, &["B1"], &gated("relu2", 0)),
            vec![
                node("Relu", &["U"], &["RL"], &[]),
                node("Mul", &["RL", "RL"], &["M"], &[]),
            ],
        ),
    );
    quantized_cases(add);
}

/// The nodes of the third product `P3` and its bias, which write `UP`.
fn third_product() -> Vec<Node> {
    vec![
        node("Transpose", &["W3"], &["T3"], &[("perm", ints(&[0, 2, 1]))]),
        node("MatMul", &["A", "T3"], &["P3"], &[]),
        node("Unsqueeze", &["B3", "ONE"], &["E3"], &[]),
        node("Add", &["P3", "E3"], &["UP"], &[]),
    ]
}

/// The cases of `QMoE` past its kernel.
fn quantized_cases(add: &mut impl FnMut(&str, Spec)) {
    let codes = |bits: i64, blocks: bool, zeros: bool| Codes {
        bits: [bits; 3],
        blocks,
        zeros,
    };
    // onnxruntime weighs the picks as normalized whether or not this is set.
    let normalized = ("normalize_routing_weights", i(1));
    let kind = |name: &str| ("activation_type", s(name));
    let biases = ["B1", "B2"];
    for (name, given, attrs) in [
        ("Relu", codes(4, false, false), vec![]),
        ("Gelu", codes(4, true, true), vec![kind("gelu")]),
        ("Silu", codes(8, false, true), vec![kind("silu")]),
        ("Identity", codes(2, true, true), vec![kind("identity")]),
    ] {
        let attrs = [attrs, vec![normalized.clone()]].concat();
        let (spec, _) = coded(WIDE, given, &biases, &attrs);
        add(&format!("QMoe{name}"), spec.summed_within(super::QMOE));
    }
    let gated = |fusion: i64| {
        vec![
            kind("swiglu"),
            ("swiglu_fusion", i(fusion)),
            ("activation_alpha", f(1.5)),
            ("activation_beta", f(0.5)),
            ("swiglu_limit", f(0.25)),
            normalized.clone(),
        ]
    };
    let routed = [&biases[..], &["RW"]].concat();
    let (spec, _) = coded(2 * WIDE, codes(4, true, false), &routed, &gated(1));
    add("QMoeRouterWeights", spec.summed_within(super::QMOE));
    let (spec, _) = coded(WIDE, codes(4, false, false), &routed, &[]);
    add("QMoeRouterWeightsAsGiven", spec.summed_within(super::QMOE));

    // onnxruntime computes the rest on CUDA alone.
    let unchanged = vec![node("Identity", &["U"], &["M"], &[])];
    let attrs = [
        kind("identity"),
        normalized.clone(),
        ("routing_type", s("sigmoid")),
        ("routed_scaling_factor", f(2.5)),
    ];
    let (spec, reals) = coded(WIDE, codes(4, true, false), &["B1"], &attrs);
    let mut sigmoid = by_nodes(spec, WIDE, &reals, unchanged);
    weigh_by_sigmoid(&mut sigmoid);
    add("QMoeSigmoid", sigmoid.summed_within(super::QMOE));
    let mixed = Codes {
        bits: [4, 8, 4],
        blocks: false,
        zeros: true,
    };
    let squared = vec![
        node("Relu", &["U"], &["RL"], &[]),
        node("Mul", &["RL", "RL"], &["M"], &[]),
    ];
    let attrs = [kind("relu2"), normalized.clone()];
    let (spec, reals) = coded(WIDE, mixed, &["B1"], &attrs);
    add(
        "QMoeWidths",
        by_nodes(spec, WIDE, &reals, squared).summed_within(super::QMOE),
    );

    let mut attrs = gated(2);
    attrs.push(("swiglu_limit_after_activation", i(1)));
    let (spec, reals) = coded(2 * WIDE, codes(3, true, true), &["B1"], &attrs);
    let mut nodes = vec![halves()];
    nodes.extend(swiglu("L", "H", true));
    add(
        "QMoeThreeBits",
        by_nodes(spec, WIDE, &reals, nodes).summed_within(super::QMOE),
    );

    let (spec, reals) = coded(WIDE, codes(3, false, true), &["B1", "C3", "B3"], &gated(0));
    let mut nodes = third_product();
    nodes.extend(swiglu("U", "UP", false));
    add(
        "QMoeApart",
        by_nodes(spec, WIDE, &reals, nodes).summed_within(super::QMOE),
    );
}

/// Weighs the picks of `by_nodes` by the sigmoid of their logits, "renormalized"
/// and times 2.5, in place of a softmax.
fn weigh_by_sigmoid(spec: &mut Spec) {
    let Some(Oracle {
        inits: Some(inits),
        nodes: Some(nodes),
        ..
    }) = &mut spec.oracle
    else {
        panic!("a mixture runs its definition");
    };
    let at = nodes
        .iter()
        .position(|n| n.op == "Softmax")
        .expect("a mixture weighs its picks");
    inits.extend(named(&[
        ("NOTHING", floats(&[], &[0.0])),
        ("FACTOR", floats(&[], &[2.5])),
    ]));
    let weighed = [
        node("Sigmoid", &["R"], &["SR"], &[]),
        node("Where", &["PB", "SR", "NOTHING"], &["SP"], &[]),
        node("ReduceSum", &["SP", "LAST"], &["SS"], &[]),
        node("Div", &["SP", "SS"], &["SD"], &[]),
        node("Mul", &["SD", "FACTOR"], &["G"], &[]),
    ];
    nodes.splice(at..=at, weighed);
}
