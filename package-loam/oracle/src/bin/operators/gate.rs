//! The cases of onnxruntime's gates and the normalizations that go with them.

use loam_oracle::model::{Attr, BFLOAT16, FLOAT, FLOAT16, Node, node};

use super::contrib_attention::small;
use super::{Oracle, Spec, T, f, float, floats, halves, i, int64, ints, named, over_halves, s, to};

const NAMES: [&str; 6] = ["A", "B", "C", "D", "E", "G"];

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    scaled_silus(add);
    gated_sums(add);
    linear_attention_gates(add);
    branchwise_norms(add);
    gated_norms(add);
    engram_gates(add);
    hyper_connections(add);
    residuals(add);
    gated_biases(add);
}

/// `op` over `fed`, its output `output` the one the case checks.
fn gating(op: &str, fed: Vec<T>, attrs: &[(&str, Attr)], output: usize) -> Spec {
    let names = &NAMES[..fed.len()];
    let inputs: Vec<(&str, T)> = names.iter().copied().zip(fed).collect();
    let outputs = [["Y", ""], ["O", "Y"]][output];
    let outputs = &outputs[..=output];
    let op = format!("com.microsoft.{op}");
    Spec::new(&inputs, vec![node(&op, names, outputs, attrs)]).microsoft()
}

/// Elements whose mean square an epsilon is not lost in.
fn tiny(dims: &[i64]) -> T {
    let count = dims.iter().product::<i64>();
    let values: Vec<f64> = (0..count)
        .map(|k| ((k * 7 % 13) as f64 - 6.0) / 4096.0)
        .collect();
    floats(dims, &values)
}

fn scaled_silus(add: &mut impl FnMut(&str, Spec)) {
    let x = || float(&[2, 3]);
    let scale = || floats(&[], &[-1.3]);
    let alpha = [("alpha", f(0.7))];
    add("ScaledSiLU", gating("ScaledSiLU", vec![x()], &alpha, 0));
    add(
        "ScaledSiLUDefaultAlpha",
        gating("ScaledSiLU", vec![x()], &[], 0),
    );
    let scaled = || gating("ScaledSiLU", vec![x(), scale()], &alpha, 0);
    add("ScaledSiLUGiven", scaled());
    add("ScaledSiLUHalf", over_halves(scaled(), &["A"]));
}

fn gated_sums(add: &mut impl FnMut(&str, Spec)) {
    let sum = |gate: T| vec![float(&[2, 3, 4]), tiny(&[2, 3, 4]), gate];
    let gate = || floats(&[2, 3, 1], &[0.3, 1.7, -0.9, 0.0, 2.3, 0.6]);
    add("GatedAdd", gating("GatedAdd", sum(gate()), &[], 0));
    add(
        "GatedAddHalf",
        over_halves(gating("GatedAdd", sum(gate()), &[], 0), &["A", "B", "C"]),
    );
    let mut fed = sum(float(&[2, 3, 5]));
    fed.push(float(&[5, 1]));
    let mut projected = gating("GatedAdd", fed, &[], 0);
    // onnxruntime projects a gate on CUDA alone.
    projected.oracle = Some(Oracle {
        nodes: Some(vec![
            node("MatMul", &["C", "D"], &["P"], &[]),
            node("Sigmoid", &["P"], &["S"], &[]),
            node("Mul", &["B", "S"], &["M"], &[]),
            node("Add", &["A", "M"], &["Y"], &[]),
        ]),
        ..Oracle::default()
    });
    add("GatedAddProjected", projected);
}

fn linear_attention_gates(add: &mut impl FnMut(&str, Spec)) {
    let fed = |projections: usize| {
        let mut fed = vec![
            float(&[2, 3, 2]),
            floats(&[2], &[0.4, -1.1]),
            floats(&[2], &[-0.8, -2.5]),
        ];
        fed.extend(std::iter::repeat_n(float(&[2, 3, 2]), projections));
        fed
    };
    let op = "LinearAttentionGate";
    add(op, gating(op, fed(0), &[], 0));
    add("LinearAttentionGateBeta", gating(op, fed(1), &[], 1));
    add(
        "LinearAttentionGateHalf",
        over_halves(gating(op, fed(0), &[], 0), &["A"]),
    );
}

fn branchwise_norms(add: &mut impl FnMut(&str, Spec)) {
    let of = |fed: Vec<T>, attrs: &[(&str, Attr)]| gating("BranchwiseRMSNorm", fed, attrs, 0);
    let epsilon = ("epsilon", f(0.03));
    let branches = [epsilon.clone(), ("num_branches", i(3))];
    let grouped = std::slice::from_ref(&epsilon);
    let x = || float(&[2, 3, 4]);
    let flat = || float(&[2, 12]);
    let ramp = |dims: &[i64]| {
        let count = dims.iter().product::<i64>();
        let values: Vec<f64> = (0..count).map(|k| 0.25 * k as f64 - 0.9).collect();
        floats(dims, &values)
    };
    add("BranchwiseRMSNormDefault", of(vec![tiny(&[2, 3, 4])], &[]));
    add("BranchwiseRMSNorm", of(vec![x(), ramp(&[4])], grouped));
    for (name, dims) in [("ByBranch", vec![3, 4]), ("ByElement", vec![12])] {
        add(
            &format!("BranchwiseRMSNorm{name}"),
            of(vec![x(), ramp(&dims)], grouped),
        );
        add(
            &format!("BranchwiseRMSNormFlat{name}"),
            of(vec![flat(), ramp(&dims)], &branches),
        );
    }
    let shared = || of(vec![flat(), ramp(&[4])], &branches);
    add("BranchwiseRMSNormFlat", shared());
    add("BranchwiseRMSNormHalf", over_halves(shared(), &["A"]));
}

fn hyper_connections(add: &mut impl FnMut(&str, Spec)) {
    let grouped = || float(&[2, 3, 4]);
    let flat = || float(&[2, 12]);
    let branches = ("num_branches", i(3));
    let scale = ("reduction_scale", f(0.4));
    let pre = |x: T, mix: &[i64], attrs: &[(&str, Attr)]| {
        gating("HyperConnectionPreMix", vec![x, float(mix)], attrs, 0)
    };
    let scaled = std::slice::from_ref(&scale);
    let both = [branches.clone(), scale.clone()];
    add("PreMixDefaults", pre(grouped(), &[2, 3], &[]));
    add("PreMixColumn", pre(grouped(), &[2, 3, 1], scaled));
    add("PreMixByElement", pre(grouped(), &[2, 3, 4], scaled));
    add("PreMixFlat", pre(flat(), &[2, 3], &both));
    add("PreMixFlatByElement", pre(flat(), &[2, 12], &both));
    add("PreMixFlatGrouped", pre(flat(), &[2, 3, 4], &both));
    add(
        "PreMixHalf",
        over_halves(pre(flat(), &[2, 12], &both), &["A", "B"]),
    );

    let post = |x: T, mix: &[i64], streams: bool, attrs: &[(&str, Attr)]| {
        let mut fed = vec![x, tiny(&[2, 4]), float(mix)];
        if streams {
            fed.push(float(&[2, 3, 3]));
        }
        gating("HyperConnectionPostMix", fed, attrs, 0)
    };
    let branches = std::slice::from_ref(&branches);
    add("PostMix", post(grouped(), &[2, 3], false, &[]));
    add("PostMixColumn", post(grouped(), &[2, 3, 1], true, &[]));
    add("PostMixFlat", post(flat(), &[2, 3, 4], true, branches));
    add(
        "PostMixHalf",
        over_halves(post(flat(), &[2, 3], true, branches), &["A", "B", "C", "D"]),
    );
}

fn gated_norms(add: &mut impl FnMut(&str, Spec)) {
    let of = |x: T, attrs: &[(&str, Attr)]| {
        let scale = floats(&[3], &[0.7, -1.2, 2.1]);
        gating("GatedRMSNorm", vec![x, scale, float(&[2, 2, 6])], attrs, 0)
    };
    let epsilon = ("epsilon", f(0.03));
    let x = || float(&[2, 2, 6]);
    for activation in ["silu", "swish", "sigmoid"] {
        add(
            &format!("GatedRMSNorm_{activation}"),
            of(x(), &[epsilon.clone(), ("activation", s(activation))]),
        );
    }
    add("GatedRMSNormDefaults", of(tiny(&[2, 2, 6]), &[]));
    add(
        "GatedRMSNormHalf",
        over_halves(of(x(), &[epsilon]), &["A", "B", "C"]),
    );
}

fn engram_gates(add: &mut impl FnMut(&str, Spec)) {
    let of = |keys: T, attrs: &[(&str, Attr)], output: usize| {
        let scale = |from: f64| {
            let values: Vec<f64> = (0..8).map(|k| from + 0.3 * f64::from(k)).collect();
            floats(&[2, 4], &values)
        };
        let mut fed = vec![
            keys,
            float(&[1, 3, 2, 4]),
            float(&[1, 3, 4]),
            scale(-0.7),
            scale(0.2),
        ];
        if output == 1 {
            fed.push(scale(0.5));
        }
        gating("EngramGate", fed, attrs, output)
    };
    let keys = || float(&[1, 3, 2, 4]);
    let epsilon = [("epsilon", f(0.03))];
    add("EngramGate", of(keys(), &epsilon, 0));
    add("EngramGateNormed", of(keys(), &epsilon, 1));
    add("EngramGateDefaultEpsilon", of(tiny(&[1, 3, 2, 4]), &[], 0));
    add(
        "EngramGateHalf",
        over_halves(of(keys(), &epsilon, 1), &NAMES),
    );
}

/// How an `AttentionResidual` of a case mixes.
#[derive(Clone, Copy)]
struct Residual {
    fixed: bool,
    normalize_values: bool,
    scale: f64,
    weight: Option<&'static [i64]>,
    /// The output the case checks, of the query row it is made by.
    row: usize,
}

/// `AttentionResidual` of 3 sources, `[2, 2, 4]` each, which onnxruntime
/// computes on CUDA alone, by the nodes its definition writes out.
fn residual(mixed: Residual) -> Spec {
    let sources = ["C", "D", "E"];
    let half = halves(48);
    let query = float(&[3, if mixed.fixed { 3 } else { 4 }]);
    let mut inputs = vec![("A", query)];
    if let Some(dims) = mixed.weight {
        inputs.push(("B", float(dims)));
    }
    inputs.extend(
        (sources.into_iter().zip(half.chunks(16))).map(|(n, x)| (n, floats(&[2, 2, 4], x))),
    );
    let held = sources.map(|n| format!("H{n}"));
    let mut nodes: Vec<Node> = (sources.iter().zip(&held))
        .map(|(n, h)| node("Cast", &[n], &[h], &[to(BFLOAT16)]))
        .collect();
    let mut oracle = nodes.clone();

    let weight = if mixed.weight.is_some() { "B" } else { "" };
    let operands = [&["A", weight], &held.each_ref().map(String::as_str)[..]].concat();
    let outputs = [["S", "O"], ["O", "S"]][mixed.row];
    let epsilon = 0.03;
    let attrs = [
        ("epsilon", f(epsilon)),
        ("output_norm_epsilon", f(2.0 * epsilon)),
        ("static_weights", i(i64::from(mixed.fixed))),
        ("normalize_values", i(i64::from(mixed.normalize_values))),
        ("scale", f(mixed.scale)),
    ];
    let op = "com.microsoft.AttentionResidual";
    nodes.push(node(op, &operands, &outputs, &attrs));
    nodes.push(node("Cast", &["S"], &["Y"], &[to(FLOAT)]));

    for h in &held {
        oracle.push(node("Cast", &[h], &[&format!("{h}F")], &[to(FLOAT)]));
        let [wide, row] = ["F", "U"].map(|step| format!("{h}{step}"));
        oracle.push(node("Unsqueeze", &[&wide, "AT"], &[&row], &[]));
    }
    let rows = held.map(|h| format!("{h}U"));
    let rows = rows.each_ref().map(String::as_str);
    oracle.push(node("Concat", &rows, &["X"], &[("axis", i(2))]));
    let unit = |x: &str, epsilon: &str, y: &str| {
        let [square, mean, sum, root] = ["2", "M", "P", "R"].map(|step| format!("{y}{step}"));
        [
            node("Mul", &[x, x], &[&square], &[]),
            node("ReduceMean", &[&square], &[&mean], &[("axes", ints(&[-1]))]),
            node("Add", &[&mean, epsilon], &[&sum], &[]),
            node("Sqrt", &[&sum], &[&root], &[]),
            node("Div", &[x, &root], &[y], &[]),
        ]
    };
    if mixed.fixed {
        oracle.push(node("MatMul", &["A", "X"], &["M"], &[]));
    } else {
        let values = if mixed.normalize_values { "K" } else { "X" };
        oracle.extend(unit("X", "SMALL", "K"));
        oracle.extend([
            node(
                "Transpose",
                &["K"],
                &["KT"],
                &[("perm", ints(&[0, 1, 3, 2]))],
            ),
            node("MatMul", &["A", "KT"], &["DOT"], &[]),
            node("Mul", &["DOT", "SCALE"], &["LOGIT"], &[]),
            node("Softmax", &["LOGIT"], &["SHARE"], &[("axis", i(-1))]),
            node("MatMul", &["SHARE", values], &["M"], &[]),
        ]);
    }
    let mut last = "M";
    if mixed.weight.is_some() {
        oracle.extend(unit("M", "LARGE", "N"));
        oracle.push(node("Mul", &["N", "B"], &["W"], &[]));
        last = "W";
    }
    oracle.extend([
        node("Gather", &[last, "ROW"], &["G"], &[("axis", i(2))]),
        node("Cast", &["G"], &["S"], &[to(BFLOAT16)]),
        node("Cast", &["S"], &["Y"], &[to(FLOAT)]),
    ]);
    let scale = if mixed.scale == 0.0 { 0.5 } else { mixed.scale };
    let mut spec = Spec::new(&inputs, nodes).microsoft();
    spec.oracle = Some(Oracle {
        inits: Some(named(&[
            ("AT", int64(&[1], &[2])),
            ("ROW", int64(&[], &[mixed.row as i64])),
            ("SMALL", floats(&[], &[epsilon])),
            ("LARGE", floats(&[], &[2.0 * epsilon])),
            ("SCALE", floats(&[], &[scale])),
        ])),
        nodes: Some(oracle),
        ..Oracle::default()
    });
    spec
}

fn residuals(add: &mut impl FnMut(&str, Spec)) {
    let plain = Residual {
        fixed: false,
        normalize_values: true,
        scale: 0.0,
        weight: None,
        row: 0,
    };
    add("AttentionResidual", residual(plain));
    add(
        "AttentionResidualRaw",
        residual(Residual {
            normalize_values: false,
            scale: 0.3,
            row: 1,
            ..plain
        }),
    );
    let fixed = Residual {
        fixed: true,
        row: 1,
        ..plain
    };
    add("AttentionResidualFixed", residual(fixed));
    for (name, weight) in [
        ("Normed", &[4][..]),
        ("NormedOnce", &[1, 4]),
        ("NormedEach", &[3, 4]),
    ] {
        add(
            &format!("AttentionResidual{name}"),
            residual(Residual {
                weight: Some(weight),
                ..fixed
            }),
        );
    }
}

/// `GatedRelativePositionBias` of 2 batches, 2 heads and 3 tokens, which
/// onnxruntime computes on CUDA alone, by the nodes its definition writes out.
fn gated_biases(add: &mut impl FnMut(&str, Spec)) {
    let fed = vec![
        float(&[2, 3, 4]),
        float(&[4]),
        float(&[1, 2, 3, 3]),
        small(&[2, 6]),
        small(&[6]),
        floats(&[1, 2, 1, 1], &[0.7, -1.2]),
    ];
    let gated = gating("GatedRelativePositionBias", fed, &[("num_heads", i(2))], 0);
    let cases = [
        ("GatedRelativePositionBias", gated.clone()),
        ("GatedRelativePositionBiasHalf", over_halves(gated, &NAMES)),
    ];
    for (name, mut case) in cases {
        let half = case.oracle.is_some();
        let [query, bias, positions, weight, line, eco] =
            NAMES.map(|n| if half { format!("W{n}") } else { n.to_string() });
        let mut nodes = Vec::new();
        if half {
            for n in NAMES {
                nodes.push(node("Cast", &[n], &[&format!("H{n}")], &[to(FLOAT16)]));
                nodes.push(node(
                    "Cast",
                    &[&format!("H{n}")],
                    &[&format!("W{n}")],
                    &[to(FLOAT)],
                ));
            }
        }
        nodes.extend([
            node("Add", &[&query, &bias], &["Q"], &[]),
            node("Reshape", &["Q", "HEADS"], &["QH"], &[]),
            node(
                "Transpose",
                &["QH"],
                &["QT"],
                &[("perm", ints(&[0, 2, 1, 3]))],
            ),
            node("MatMul", &["QT", &weight], &["P"], &[]),
            node("Add", &["P", &line], &["L"], &[]),
            node("Reshape", &["L", "HALVES"], &["LH"], &[]),
            node("ReduceSum", &["LH", "LAST"], &["T"], &[("keepdims", i(0))]),
            node("Sigmoid", &["T"], &["GATES"], &[]),
            node("Split", &["GATES"], &["U", "R"], &[("axis", i(3))]),
            node("Mul", &["R", &eco], &["RE"], &[]),
            node("Sub", &["RE", "ONE"], &["RS"], &[]),
            node("Mul", &["U", "RS"], &["UR"], &[]),
            node("Add", &["UR", "TWO"], &["F"], &[]),
            node("Mul", &["F", &positions], &["M"], &[]),
            node(
                "Cast",
                &["M"],
                &["Y"],
                &[to(if half { FLOAT16 } else { FLOAT })],
            ),
        ]);
        case.oracle = Some(Oracle {
            inits: Some(named(&[
                ("HEADS", int64(&[4], &[2, 3, 2, 2])),
                ("HALVES", int64(&[5], &[2, 2, 3, 2, 3])),
                ("LAST", int64(&[1], &[-1])),
                ("ONE", floats(&[], &[1.0])),
                ("TWO", floats(&[], &[2.0])),
            ])),
            nodes: Some(nodes),
            ..case.oracle.unwrap_or_default()
        });
        add(name, case);
    }
}
