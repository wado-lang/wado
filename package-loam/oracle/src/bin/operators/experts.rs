//! The cases of onnxruntime's mixture of experts over float weights.

use loam_oracle::model::{Attr, BOOL, Node, node};

use super::block_product::greatest;
use super::contrib_attention::small;
use super::{Spec, T, defined, f, float, floats, i, int64, ints, one, s, to};

const EXPERTS: i64 = 4;
const HIDDEN: i64 = 3;
const INNER: i64 = 5;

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

/// `given`, of 2 experts a token and a first bias alone, which onnxruntime runs
/// by what its documentation says: `middle` computes `M`, what an expert's
/// second product reads, from `U`, its first.
fn by_definition(given: Spec, middle: Vec<Node>) -> Spec {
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
    given.by(
        &[
            ("PICKED", int64(&[1], &[2])),
            ("EACH", int64(&[2], &[INNER, INNER])),
            ("ZERO", int64(&[1], &[0])),
            ("ONE", int64(&[1], &[1])),
            ("LAST", int64(&[1], &[-1])),
            ("LOW", floats(&[], &[-1e9])),
            ("LIMIT", floats(&[], &[0.25])),
            ("LEAST", floats(&[], &[-0.25])),
            ("ALPHA", floats(&[], &[1.5])),
            ("BETA", floats(&[], &[0.5])),
        ],
        nodes,
    )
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
    let mut apart = vec![
        node("Transpose", &["W3"], &["T3"], &[("perm", ints(&[0, 2, 1]))]),
        node("MatMul", &["A", "T3"], &["P3"], &[]),
        node("Unsqueeze", &["B3", "ONE"], &["E3"], &[]),
        node("Add", &["P3", "E3"], &["UP"], &[]),
    ];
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
}
