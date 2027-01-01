//! The cases of onnxruntime's products by a weight quantized in blocks, alone
//! and fused with what surrounds them, and of the router and the attention that
//! go with them in one decoder layer.

use std::slice::from_ref;

use loam_oracle::model::{
    Attr, BFLOAT16, BOOL, FLOAT, FLOAT8E4M3FN, FLOAT16, INT32, Node, UINT8, node,
};

use super::{
    Spec, T, bytes, f, float, floats, held_in, i, int64, integers, ints, one, over_halves, s,
    scales, to,
};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    unpacked_zeros(add);
    listed_blocks(add);
    omitted(add);
    four_bit_floats(add);
    adapted(add);
    fused(add);
    fused_forms(add);
    routed(add);
    latent(add);
    fp4_weights(add);
    fp8_weights(add);
    gathered_tables(add);
}

/// `MatMulNBits` of 40 columns into 3 rows by blocks of 32, whose operands after
/// `A` are `given` by their places.
fn nbits(bits: i64, given: &[(usize, &'static str, T)]) -> Spec {
    let mut operands = vec!["A"];
    for (at, name, _) in given {
        operands.resize(*at, "");
        operands.push(name);
    }
    let attrs = [
        ("K", i(40)),
        ("N", i(3)),
        ("bits", i(bits)),
        ("block_size", i(32)),
    ];
    let inits: Vec<(&str, T)> = given.iter().map(|(_, n, t)| (*n, t.clone())).collect();
    Spec::new(
        &[("A", float(&[1, 2, 40]))],
        one("com.microsoft.MatMulNBits", &operands, &attrs),
    )
    .inits(&inits)
    .microsoft()
}

/// A zero point for each block, in the element of `A`.
fn unpacked_zeros(add: &mut impl FnMut(&str, Spec)) {
    let zeros = floats(&[3, 2], &[7.0, 8.0, 3.0, 0.0, 15.0, 9.0]);
    let given = |bits: i64| {
        [
            (1, "B", bytes(&[3, 2, 4 * bits], 1)),
            (2, "S", scales(&[3, 2])),
            (3, "Z", zeros.clone()),
            (5, "C", floats(&[3], &[0.5, -1.0, 2.0])),
        ]
    };
    add("NBitsFloatZeros", nbits(4, &given(4)[..3]));
    // onnxruntime takes such zero points of 2 and 4 bits alone.
    add("NBits2FloatZerosBias", nbits(2, &given(2)));
}

/// The scales and the zero points in one axis, each row's after the last's, as
/// onnxruntime takes them beside the two axes its documentation states.
fn listed_blocks(add: &mut impl FnMut(&str, Spec)) {
    let given = |zeros: T| {
        [
            (1, "B", bytes(&[3, 2, 16], 1)),
            (2, "S", scales(&[6])),
            (3, "Z", zeros),
        ]
    };
    add(
        "NBitsListedScales",
        nbits(4, &given(bytes(&[3, 1], 2))[..2]),
    );
    add("NBitsListedZeros", nbits(4, &given(bytes(&[3], 2))));
    let floats = floats(&[6], &[7.0, 8.0, 3.0, 0.0, 15.0, 9.0]);
    add("NBitsListedFloatZeros", nbits(4, &given(floats)));
}

/// "B may represent an omitted projection by replacing one or more dimensions of
/// its packed shape (N, `k_blocks`, `blob_size`) with 0", and "Y is filled with
/// zeros (or the broadcast bias, if provided)". The onnxruntime the oracle runs
/// refuses one, so the product by a weight of zeros judges it.
fn omitted(add: &mut impl FnMut(&str, Spec)) {
    let given = [
        (1, "B", bytes(&[3, 0, 16], 1)),
        (2, "S", scales(&[3, 0])),
        (5, "C", floats(&[3], &[0.5, -1.0, 2.0])),
    ];
    let nothing = [("Nothing", floats(&[40, 3], &[0.0; 120]))];
    let by_nothing = one("MatMul", &["A", "Nothing"], &[]);
    add(
        "NBitsOmitted",
        nbits(4, &given[..2]).by(&nothing, by_nothing),
    );
    let mut biased = vec![node("MatMul", &["A", "Nothing"], &["Product"], &[])];
    biased.extend(one("Add", &["Product", "C"], &[]));
    add("NBitsOmittedBias", nbits(4, &given).by(&nothing, biased));
}

/// `MatMulBnb4` by a weight of `n` rows of `k`, whose codes are of the type
/// `attrs` name.
fn bnb4(a: T, [k, n]: [i64; 2], packed: T, attrs: &[(&str, Attr)]) -> Spec {
    let blocks = (n * k + 15) / 16;
    let mut all = vec![("K", i(k)), ("N", i(n)), ("block_size", i(16))];
    all.extend(attrs.iter().cloned());
    Spec::new(
        &[("A", a)],
        one("com.microsoft.MatMulBnb4", &["A", "B", "S"], &all),
    )
    .inits(&[("B", packed), ("S", scales(&[blocks]))])
    .microsoft()
}

fn four_bit_floats(add: &mut impl FnMut(&str, Spec)) {
    // Each of the 16 codes once, by a matrix of ones on the diagonal.
    let unit: Vec<f64> = (0..256)
        .map(|at| if at % 17 == 0 { 1.0 } else { 0.0 })
        .collect();
    let codes: Vec<i64> = (0..8).map(|at| 2 * at + 16 * (2 * at + 1)).collect();
    for (name, kind) in [("Fp4", 0), ("Nf4", 1)] {
        add(
            &format!("Bnb4{name}Codes"),
            bnb4(
                floats(&[16, 16], &unit),
                [16, 1],
                integers(UINT8, &[8], &codes),
                &[("quant_type", i(kind))],
            ),
        );
    }
    // Rows that blocks and bytes cross, the last code alone in its byte.
    let nf4 = ("quant_type", i(1));
    let crossed = |a: T, attrs: &[(&str, Attr)]| bnb4(a, [7, 5], bytes(&[18], 3), attrs);
    add("Bnb4", crossed(float(&[2, 2, 7]), from_ref(&nf4)));
    // onnxruntime transposes the weight whatever `transB` says, and leaves the
    // columns past it unwritten. So the weight here is what the forward product
    // makes of an identity.
    let identity: Vec<f64> = (0..49)
        .map(|at| if at % 8 == 0 { 1.0 } else { 0.0 })
        .collect();
    let forward = [("K", i(7)), ("N", i(5)), ("block_size", i(16)), nf4.clone()];
    add(
        "Bnb4Backward",
        crossed(float(&[2, 5]), &[nf4, ("transB", i(0))]).by(
            &[("EYE", floats(&[7, 7], &identity))],
            vec![
                node(
                    "com.microsoft.MatMulBnb4",
                    &["EYE", "B", "S"],
                    &["COLUMNS"],
                    &forward,
                ),
                node("Transpose", &["COLUMNS"], &["W"], &[]),
                node("MatMul", &["A", "W"], &["Y"], &[]),
            ],
        ),
    );
}

/// The columns of every weight.
const WIDTH: i64 = 32;

/// The rank of every adapter, which is no multiple of its block.
const RANK: i64 = 5;

/// How the base weights are packed.
fn packing() -> [(&'static str, Attr); 2] {
    [("bits", i(4)), ("block_size", i(32))]
}

/// `y = x * weight`, by a weight `{name}B` of `k` columns and `n` rows, with its
/// scales `{name}S` and the bias `bias` names.
fn product(
    x: &str,
    name: &str,
    [k, n]: [i64; 2],
    bias: &str,
    packed: &[(&str, Attr)],
    y: &str,
) -> Node {
    let mut attrs = vec![("K", i(k)), ("N", i(n))];
    attrs.extend(packed.iter().cloned());
    let [b, scale] = ["B", "S"].map(|part| format!("{name}{part}"));
    node(
        "com.microsoft.MatMulNBits",
        &[x, &b, &scale, "", "", bias],
        &[y],
        &attrs,
    )
}

/// The projection `y` of `x` into `rows`, by the weight of `name` and, where
/// `adapted`, its adapter `{name}D` and `{name}U`.
fn projection(x: &str, name: &str, rows: i64, biased: bool, adapted: bool, y: &str) -> Vec<Node> {
    let bias = if biased {
        format!("{name}C")
    } else {
        String::new()
    };
    if !adapted {
        return vec![product(x, name, [WIDTH, rows], &bias, &packing(), y)];
    }
    let small = [("bits", i(8)), ("block_size", i(16))];
    let [base, down, up] = ["base", "down", "up"].map(|step| format!("{y}{step}"));
    vec![
        product(x, name, [WIDTH, rows], &bias, &packing(), &base),
        product(x, &format!("{name}D"), [WIDTH, RANK], "", &small, &down),
        product(&down, &format!("{name}U"), [RANK, rows], "", &small, &up),
        node("Add", &[&base, &up], &[y], &[]),
    ]
}

/// The operands of the projection `name` into `rows`: its weight, scales and
/// bias, then its adapter's.
fn weights(name: &str, rows: i64, seed: usize) -> [Vec<(String, T)>; 2] {
    let bias: Vec<f64> = (0..rows).map(|at| at as f64 / 4.0 - 0.5).collect();
    [
        vec![
            (format!("{name}B"), bytes(&[rows, 1, 16], seed)),
            (format!("{name}S"), scales(&[rows, 1])),
            (format!("{name}C"), floats(&[rows], &bias)),
        ],
        vec![
            (format!("{name}DB"), bytes(&[RANK, 2, 16], seed + 1)),
            (format!("{name}DS"), scales(&[RANK, 2])),
            (format!("{name}UB"), bytes(&[rows, 1, 16], seed + 2)),
            (format!("{name}US"), scales(&[rows, 1])),
        ],
    ]
}

/// How an adapter is packed.
fn adapter() -> [(&'static str, Attr); 2] {
    [("lora_bits", i(8)), ("lora_block_size", i(16))]
}

fn adapted(add: &mut impl FnMut(&str, Spec)) {
    let mut attrs = vec![("K", i(WIDTH)), ("N", i(3))];
    attrs.extend(packing());
    attrs.extend(adapter());
    let [mut held, lora] = weights("G", 3, 1);
    held.pop();
    held.extend(lora);
    let empty = |mut held: Vec<(String, T)>, name: &str, dims: &[i64]| {
        let at = held.iter().position(|(n, _)| n == name).expect("a weight");
        held[at].1 = bytes(dims, 0);
        held
    };
    for (name, held, applied) in [
        ("", held.clone(), true),
        ("NoUp", empty(held.clone(), "GUB", &[3, 0, 16]), false),
        ("NoDown", empty(held, "GDB", &[0, 2, 16]), false),
    ] {
        let held: Vec<(&str, T)> = held.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        let mut operands = vec!["A"];
        operands.extend(held.iter().map(|(n, _)| *n));
        let case = Spec::new(
            &[("A", float(&[2, 2, WIDTH]))],
            one("com.microsoft.MatMulNBitsQLoRA", &operands, &attrs),
        );
        add(
            &format!("NBitsQLoRA{name}"),
            case.inits(&held)
                .microsoft()
                .by(&[], projection("A", "G", 3, false, applied, "Y")),
        );
    }
}

/// What a case of the fused projections has besides them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Has {
    Norm,
    Skip,
    Bias,
    Adapter,
}

/// `op`, which reads one normalized input by each of `parts`, a weight and its
/// rows. The case checks the output `checked`, whose value the nodes `last`
/// makes of the projections, each named after its weight.
fn fusion(
    op: &str,
    parts: &[(&str, i64)],
    has: &[Has],
    checked: usize,
    attrs: &[(&str, Attr)],
    last: Vec<Node>,
) -> Spec {
    let [normed, skips, biased, adapted] =
        [Has::Norm, Has::Skip, Has::Bias, Has::Adapter].map(|h| has.contains(&h));
    let mut inputs = vec![("A", float(&[2, 2, WIDTH]))];
    let mut inits = Vec::new();
    let mut operands = vec!["A".to_string(), String::new(), String::new()];
    let epsilon = [("epsilon", f(0.25))];
    let mut nodes = Vec::new();
    if skips {
        let skip: Vec<f64> = (0..4 * WIDTH).map(|at| (at % 7) as f64 / 8.0).collect();
        inputs.push(("D", floats(&[2, 2, WIDTH], &skip)));
        operands[1] = "D".into();
    }
    if normed {
        let scale: Vec<f64> = (0..WIDTH).map(|at| 0.5 + (at % 5) as f64 / 4.0).collect();
        inits.push(("N".to_string(), floats(&[WIDTH], &scale)));
        operands[2] = "N".into();
        nodes.push(if skips {
            node(
                "com.microsoft.SkipSimplifiedLayerNormalization",
                &["A", "D", "N"],
                &["X", "", "", "R"],
                &epsilon,
            )
        } else {
            node(
                "SimplifiedLayerNormalization",
                &["A", "N"],
                &["X"],
                &epsilon,
            )
        });
    } else {
        nodes.push(node("Identity", &["A"], &["X"], &[]));
    }
    let mut adapters = Vec::new();
    for (at, (name, rows)) in parts.iter().enumerate() {
        nodes.extend(projection("X", name, *rows, biased, adapted, name));
        let [mut base, lora] = weights(name, *rows, 3 * at);
        operands.extend(base.iter().map(|(n, _)| n.clone()));
        if !biased {
            base.pop();
            *operands.last_mut().expect("a bias") = String::new();
        }
        inits.extend(base);
        if adapted {
            adapters.extend(lora);
        }
    }
    operands.extend(adapters.iter().map(|(n, _)| n.clone()));
    inits.extend(adapters);
    nodes.extend(last);
    let mut all = vec![("K", i(WIDTH))];
    all.extend(packing());
    all.extend(attrs.iter().cloned());
    if normed {
        all.extend(epsilon);
    }
    if adapted {
        all.extend(adapter());
    }
    // Three projections are three outputs, and two are gated into one.
    let least = if parts.len() == 3 { 3 } else { 1 };
    let mut outputs = ["O0", "O1", "O2", "O3"][..least.max(checked + 1)].to_vec();
    outputs[checked] = "Y";
    let operands: Vec<&str> = operands.iter().map(String::as_str).collect();
    let inits: Vec<(&str, T)> = inits.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
    let only = node(&format!("com.microsoft.{op}"), &operands, &outputs, &all);
    Spec::new(&inputs, vec![only])
        .inits(&inits)
        .microsoft()
        .by(&[], nodes)
}

/// The nodes that gate the projection `P` by `G`.
fn gated() -> Vec<Node> {
    vec![
        node("Sigmoid", &["G"], &["GS1"], &[]),
        node("Mul", &["G", "GS1"], &["GA"], &[]),
        node("Mul", &["GA", "P"], &["Y"], &[]),
    ]
}

/// `MatMulNBitsMlp` by projections as `MatMulNBits` takes them alone: with the
/// scales in one axis, and omitted, each leaving its bias.
fn fused_forms(add: &mut impl FnMut(&str, Spec)) {
    let form = |blocks: i64, scales_dims: &[i64]| {
        let mut held = Vec::new();
        for (name, seed) in [("G", 0), ("P", 3)] {
            let [base, _] = weights(name, 3, seed);
            held.extend(base);
        }
        for (name, t) in &mut held {
            match &name[1..] {
                "B" => *t = bytes(&[3, blocks, 16], 1),
                "S" => *t = scales(scales_dims),
                _ => {}
            }
        }
        let mut operands = vec!["A", "", ""];
        operands.extend(held.iter().map(|(n, _)| n.as_str()));
        let mut attrs = vec![("K", i(WIDTH)), ("N", i(3)), ("activation", s("silu"))];
        attrs.extend(packing());
        let inits: Vec<(&str, T)> = held.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
        Spec::new(
            &[("A", float(&[2, 2, WIDTH]))],
            one("com.microsoft.MatMulNBitsMlp", &operands, &attrs),
        )
        .inits(&inits)
        .microsoft()
    };
    let mut listed = Vec::new();
    for name in ["G", "P"] {
        listed.extend(projection("A", name, 3, true, false, name));
    }
    listed.extend(gated());
    add("NBitsMlpListedScales", form(1, &[3]).by(&[], listed));
    let nothing = [("Nothing", floats(&[WIDTH, 3], &[0.0; 3 * WIDTH as usize]))];
    let mut biases = vec![
        node("MatMul", &["A", "Nothing"], &["Product"], &[]),
        node("Add", &["Product", "GC"], &["G"], &[]),
        node("Add", &["Product", "PC"], &["P"], &[]),
    ];
    biases.extend(gated());
    add("NBitsMlpOmitted", form(0, &[3, 0]).by(&nothing, biases));
}

fn fused(add: &mut impl FnMut(&str, Spec)) {
    use Has::{Adapter, Bias, Norm, Skip};
    let summed = || vec![node("Identity", &["R"], &["Y"], &[])];
    let mlp = [("N", i(3)), ("activation", s("silu"))];
    let halves = [("G", 3), ("P", 3)];
    for (name, has, checked) in [
        ("NBitsMlp", &[][..], 0),
        ("NBitsMlpNorm", &[Norm, Bias], 0),
        ("NBitsMlpSkip", &[Norm, Skip], 0),
        ("NBitsMlpSum", &[Norm, Skip], 1),
        ("NBitsQLoRAMlp", &[Norm, Skip, Adapter], 0),
        ("NBitsQLoRAMlpAlone", &[Bias, Adapter], 0),
        ("NBitsQLoRAMlpSum", &[Norm, Skip, Adapter], 1),
    ] {
        let op = if has.contains(&Adapter) {
            "MatMulNBitsQLoRAMlp"
        } else {
            "MatMulNBitsMlp"
        };
        let last = if checked == 0 { gated() } else { summed() };
        add(name, fusion(op, &halves, has, checked, &mlp, last));
    }
    let qkv = [("Nq", i(4)), ("Nkv", i(2))];
    let parts = [("Q", 4), ("L", 2), ("V", 2)];
    for (name, has, checked) in [
        ("NBitsQkv", &[Norm][..], 0),
        ("NBitsQkvKey", &[Norm, Bias], 1),
        ("NBitsQkvValue", &[Norm, Skip], 2),
        ("NBitsQkvSum", &[Norm, Skip], 3),
        ("NBitsQLoRAQkv", &[Norm, Adapter], 0),
        ("NBitsQLoRAQkvKey", &[Norm, Bias, Adapter], 1),
        ("NBitsQLoRAQkvValue", &[Norm, Skip, Bias, Adapter], 2),
        ("NBitsQLoRAQkvSum", &[Norm, Skip, Adapter], 3),
    ] {
        let op = if has.contains(&Adapter) {
            "MatMulNBitsQLoRAQkv"
        } else {
            "MatMulNBitsQkv"
        };
        let last = if checked == 3 {
            summed()
        } else {
            vec![node("Identity", &[parts[checked].0], &["Y"], &[])]
        };
        add(name, fusion(op, &parts, has, checked, &qkv, last));
    }
}

/// The nodes that give `y`: `Exp` of each of the `k` greatest of a row of `x`
/// where it lies, else 0. So `y` is 0 at one of them that `x` masks by a value
/// `Exp` rounds to 0.
pub(super) fn greatest(x: &str, k: &str, y: &str) -> [Node; 5] {
    let [values, at, shape, none, ones] = ["V", "I", "S", "N", "O"].map(|n| format!("{y}{n}"));
    [
        node("TopK", &[x, k], &[&values, &at], &[]),
        node("Shape", &[x], &[&shape], &[]),
        node("ConstantOfShape", &[&shape], &[&none], &[]),
        node("Exp", &[&values], &[&ones], &[]),
        node(
            "ScatterElements",
            &[&none, &at, &ones],
            &[y],
            &[("axis", i(1))],
        ),
    ]
}

/// The nodes of `MoEGroupRouter` over 4 groups of 2 experts, which write `Y`.
fn routing_nodes() -> Vec<Node> {
    let mut nodes = vec![
        node("Reshape", &["A", "ROWS"], &["AR"], &[]),
        node("Sigmoid", &["AR"], &["SG"], &[]),
        node("Add", &["SG", "B"], &["SB"], &[]),
        node("Reshape", &["SB", "GROUPS"], &["GR"], &[]),
        node("TopK", &["GR", "INNER"], &["GV", "GI"], &[]),
        node("ReduceSum", &["GV", "LAST"], &["GS"], &[("keepdims", i(0))]),
    ];
    nodes.extend(greatest("GS", "ACTIVE", "GM"));
    nodes.extend([
        node("Cast", &["GM"], &["GB"], &[to(BOOL)]),
        node("Unsqueeze", &["GB", "LAST"], &["GU"], &[]),
        node("Expand", &["GU", "GROUPS"], &["GE"], &[]),
        node("Reshape", &["GE", "ROWS"], &["ON"], &[]),
        node("Where", &["ON", "SB", "LOW"], &["MS"], &[]),
    ]);
    nodes.extend(greatest("MS", "PICKED", "EM"));
    nodes.extend([
        node("Cast", &["EM"], &["EB"], &[to(BOOL)]),
        node("Max", &["SG", "TINY"], &["HELD"], &[]),
        node("Log", &["HELD"], &["LG"], &[]),
        node("Where", &["EB", "LG", "SENTINEL"], &["Y"], &[]),
    ]);
    nodes
}

fn routed(add: &mut impl FnMut(&str, Spec)) {
    // Scores apart from one another in each row.
    let logits: Vec<f64> = (0..24)
        .map(|at| f64::from(at * 5 % 24) / 4.0 - 3.0)
        .collect();
    let bias = [0.0, 0.3, -0.2, 0.1, 0.0, -0.4, 0.2, 0.05];
    let router = |inputs: &[(&str, T)], outputs: &[&str], attrs: &[(&str, Attr)]| {
        let mut operands = vec!["A", "B"];
        operands.extend(inputs.iter().skip(1).map(|(n, _)| *n));
        Spec::new(
            inputs,
            vec![node(
                "com.microsoft.MoEGroupRouter",
                &operands,
                outputs,
                attrs,
            )],
        )
        .inits(&[("B", floats(&[8], &bias))])
        .microsoft()
    };
    for (name, dims, summed) in [("", &[3, 8][..], 1), ("WideGroups", &[3, 1, 8], 9)] {
        let attrs = [
            ("top_k", i(3)),
            ("n_group", i(4)),
            ("topk_group", i(2)),
            ("group_topk", i(summed)),
            ("router_sentinel", f(-7.5)),
        ];
        let inits = [
            ("ROWS", int64(&[2], &[3, 8])),
            ("GROUPS", int64(&[3], &[3, 4, 2])),
            ("INNER", int64(&[1], &[summed.min(2)])),
            ("ACTIVE", int64(&[1], &[2])),
            ("PICKED", int64(&[1], &[3])),
            ("LAST", int64(&[1], &[-1])),
            ("LOW", floats(&[], &[-1e9])),
            ("TINY", floats(&[], &[1e-20])),
            ("SENTINEL", floats(&[], &[-7.5])),
        ];
        add(
            &format!("GroupRouter{name}"),
            router(&[("A", floats(dims, &logits))], &["Y"], &attrs).by(&inits, routing_nodes()),
        );
    }
    let attrs = [("top_k", i(3))];
    let scored = |x: &str, biased: bool| {
        let mut nodes = vec![node("Sigmoid", &[x], &["SG"], &[])];
        nodes.push(if biased {
            node("Add", &["SG", "B"], &["Y"], &[])
        } else {
            node("Identity", &["SG"], &["Y"], &[])
        });
        nodes
    };
    let fed = [("A", floats(&[3, 8], &logits))];
    for (name, outputs, biased) in [
        ("Scores", ["", "Y", "O2"], true),
        ("Weights", ["", "O1", "Y"], false),
    ] {
        add(
            &format!("GroupRouter{name}"),
            router(&fed, &outputs, &attrs).by(&[], scored("A", biased)),
        );
    }
    let fed = [("A", float(&[2, 256])), ("P", scales(&[8, 256]))];
    let mut nodes = vec![
        node("Transpose", &["P"], &["PT"], &[]),
        node("MatMul", &["A", "PT"], &["AP"], &[]),
    ];
    nodes.extend(scored("AP", true));
    add(
        "GroupRouterProjected",
        router(&fed, &["", "Y", "O2"], &attrs).by(&[], nodes),
    );
}

/// The nodes of `MultiHeadLatentAttention` by 2 heads of 4 over the rows `C`,
/// where `MASK` lets it, which write `O`.
fn latent_nodes() -> Vec<Node> {
    let swapped = [("perm", ints(&[0, 2, 1, 3]))];
    vec![
        node("Reshape", &["Q", "HEADS"], &["QH"], &[]),
        node("Transpose", &["QH"], &["QT"], &swapped),
        node(
            "Transpose",
            &["C"],
            &["CT"],
            &[("perm", ints(&[0, 1, 3, 2]))],
        ),
        node("MatMul", &["QT", "CT"], &["QC"], &[]),
        node("Mul", &["QC", "SCALE"], &["SC"], &[]),
        node("Add", &["SC", "MASK"], &["SM"], &[]),
        node("Softmax", &["SM"], &["SP"], &[("axis", i(-1))]),
        node("Slice", &["C", "FROM", "UNTIL", "AXIS"], &["VC"], &[]),
        node("MatMul", &["SP", "VC"], &["VO"], &[]),
        node("Transpose", &["VO"], &["VT"], &swapped),
        node("Reshape", &["VT", "MERGED"], &["O"], &[]),
    ]
}

fn latent(add: &mut impl FnMut(&str, Spec)) {
    let attrs = [
        ("num_heads", i(2)),
        ("scale", f(0.3)),
        ("v_head_size", i(3)),
        ("v_offset", i(1)),
    ];
    // Each cache holds `past` rows, of which the total leaves `spare` out: one
    // that spares the rows is a buffer the new ones are written in.
    for (name, rows, past, spare, short, offset, checked) in [
        ("", 3, 0, 0, 0, 1, 0),
        ("Padded", 3, 0, 0, 1, 1, 0),
        ("Present", 3, 0, 0, 0, 1, 1),
        ("Past", 1, 2, 0, 0, 1, 0),
        ("PastRows", 2, 2, 0, 0, 0, 0),
        ("PastPresent", 2, 2, 0, 0, 0, 1),
        ("PastPadded", 2, 2, 0, 1, 1, 0),
        ("PastPaddedPresent", 2, 2, 0, 1, 1, 1),
        ("Shared", 2, 5, 3, 0, 1, 0),
        ("SharedPresent", 2, 5, 3, 0, 1, 1),
        ("SharedPadded", 2, 5, 3, 1, 1, 0),
        ("SharedPaddedPresent", 2, 5, 3, 1, 1, 1),
    ] {
        let mut inputs = vec![("Q", float(&[2, rows, 8])), ("K", float(&[2, rows, 4]))];
        let total = rows + past - spare;
        let held = if spare > 0 { past } else { total };
        // The last batch entry is `short` of the total. The run computes the
        // lengths of the one cache, and the build knows those of the other.
        let last = [total - 1, total - 1 - short];
        // "the new rows in 'key' are written at rows [seqlens_k + 1 -
        // sequence_length, seqlens_k + 1) of each batch entry", and a first
        // prompt's from row 0.
        let first = last.map(|l| (l + 1 - rows).max(0));
        let mut inits = vec![("T", integers(INT32, &[], &[total]))];
        let mut only = Vec::new();
        if short > 0 && spare == 0 {
            inputs.push(("LI", int64(&[2], &last)));
            only.push(node("Cast", &["LI"], &["L"], &[to(INT32)]));
        } else {
            inits.push(("L", integers(INT32, &[2], &last)));
        }
        let mut nodes = vec![node("Unsqueeze", &["K", "ONE"], &["KU"], &[])];
        if past > 0 {
            inputs.push(("P", float(&[2, 1, past, 4])));
            nodes.push(node("Concat", &["P", "KU"], &["J"], &[("axis", i(2))]));
            nodes.push(node("GatherND", &["J", "PLACES"], &["C"], &[]));
        } else {
            nodes.push(node("Identity", &["KU"], &["C"], &[]));
        }
        nodes.extend(latent_nodes());
        nodes.push(node("Identity", &[["O", "C"][checked]], &["Y"], &[]));
        // A row attends to the filled ones up to itself.
        let mask: Vec<f64> = (0..2 * rows * held)
            .map(|at| {
                let [batch, row, column] = [at / (rows * held), at / held % rows, at % held];
                let [first, last] = [first, last].map(|of| of[batch as usize]);
                let filled = column <= first + row && column <= last;
                if filled { 0.0 } else { -1e9 }
            })
            .collect();
        // Where among the past and the new rows each cached row comes from. The
        // documentation leaves the ones after an entry's last open: they hold the
        // newest row here, and a buffer's what it held.
        let places: Vec<i64> = (0..2 * held)
            .flat_map(|at| {
                let [batch, row] = [at / held, at % held];
                let new = row - first[batch as usize];
                let is_kept = new < 0 || spare > 0 && new >= rows;
                let from = if is_kept {
                    row
                } else {
                    past + new.min(rows - 1)
                };
                [batch, 0, from]
            })
            .collect();
        only.push(node(
            "com.microsoft.MultiHeadLatentAttention",
            &["Q", "K", if past > 0 { "P" } else { "" }, "L", "T"],
            [&["Y"][..], &["O", "Y"]][checked],
            &attrs[..if offset == 0 { 3 } else { 4 }],
        ));
        let case = Spec::new(&inputs, only).inits(&inits).microsoft();
        let inits = [
            ("ONE", int64(&[1], &[1])),
            ("HEADS", int64(&[4], &[2, rows, 2, 4])),
            ("SCALE", floats(&[], &[0.3])),
            ("MASK", floats(&[2, 1, rows, held], &mask)),
            ("FROM", int64(&[1], &[offset])),
            ("UNTIL", int64(&[1], &[offset + 3])),
            ("AXIS", int64(&[1], &[3])),
            ("MERGED", int64(&[3], &[2, rows, 6])),
            ("PLACES", int64(&[2, 1, held, 3], &places)),
        ];
        add(&format!("LatentAttention{name}"), case.by(&inits, nodes));
    }
}

/// The float of `code` in E4M3.
fn e4m3(code: u8) -> f64 {
    let exponent = i32::from(code >> 3 & 15);
    let mantissa = f64::from(code & 7);
    let size = if exponent == 0 {
        mantissa / 8.0 * 2f64.powi(-6)
    } else {
        (1.0 + mantissa / 8.0) * 2f64.powi(exponent - 7)
    };
    if code < 128 { size } else { -size }
}

/// `MatMulBlockQuantizedFp4Weight` by a weight of `n` rows of `k` codes, in
/// blocks of `block`, over floats held in `element`. onnxruntime computes it on
/// CUDA alone, so it runs the product by the weight the documentation gives.
fn fp4(a: T, [k, n, block]: [i64; 3], element: i32, bias: bool, attrs: &[(&str, Attr)]) -> Spec {
    const E2M1: [f64; 8] = [0.0, 0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0];
    // Of either sign, the least and the largest exponent, and no exponent.
    const SCALES: [u8; 7] = [0x38, 0xba, 0x03, 0x45, 0x0c, 0xb0, 0x41];
    let packed = bytes(&[n, k / 2], 5);
    let codes = packed.values.clone().expect("the codes are given");
    let blocks = (k + block - 1) / block;
    let scales: Vec<u8> = (0..(n * blocks) as usize)
        .map(|at| SCALES[at % 7])
        .collect();
    let mut weight = vec![0.0; (k * n) as usize];
    for row in 0..n {
        for column in 0..k {
            let byte = codes.ints()[(row * (k / 2) + column / 2) as usize];
            let code = (byte >> (4 * (column % 2)) & 15) as usize;
            let given = if code < 8 {
                E2M1[code]
            } else {
                -E2M1[code - 8]
            };
            let scale = e4m3(scales[(row * blocks + column / block) as usize]);
            weight[(column * n + row) as usize] = given * 0.375 * scale;
        }
    }
    let mut inputs = vec![("A", a)];
    let mut operands = vec!["A", "B", "L", "T"];
    if bias {
        inputs.push(("C", float(&[n])));
        operands.extend(["U", "C"]);
    }
    let spelled: Vec<i64> = scales.iter().map(|code| i64::from(*code)).collect();
    let case = Spec::new(
        &inputs,
        one(
            "com.microsoft.MatMulBlockQuantizedFp4Weight",
            &operands,
            attrs,
        ),
    )
    .inits(&[
        ("B", packed),
        ("L", integers(UINT8, &[n, blocks], &spelled)),
        ("T", floats(&[], &[0.375])),
        ("U", floats(&[], &[7.0])),
    ])
    .microsoft();
    let mut nodes = vec![
        node("Cast", &["W"], &["WN"], &[to(element)]),
        node("Cast", &["WN"], &["WW"], &[to(FLOAT)]),
        node("MatMul", &["WA", "WW"], &["P"], &[]),
    ];
    let mut last = "P";
    if bias {
        nodes.push(node("Add", &["P", "WC"], &["Q"], &[]));
        last = "Q";
    }
    nodes.push(node("Cast", &[last], &["R"], &[to(element)]));
    nodes.push(node("Cast", &["R"], &["Y"], &[to(FLOAT)]));
    held_in(
        case,
        |_| element,
        &[("W", floats(&[k, n], &weight))],
        &nodes,
    )
}

fn fp4_weights(add: &mut impl FnMut(&str, Spec)) {
    let blocks_of_4 = [("block_size", i(4))];
    // The last block of a row holds two of its ten codes.
    let sizes = [10, 3, 4];
    add(
        "Fp4Weight",
        fp4(float(&[2, 10]), sizes, FLOAT16, false, &blocks_of_4),
    );
    add(
        "Fp4WeightBias",
        fp4(float(&[2, 2, 10]), sizes, BFLOAT16, true, &blocks_of_4),
    );
    add(
        "Fp4WeightDefaultBlock",
        fp4(float(&[1, 20]), [20, 2, 16], FLOAT16, false, &[]),
    );
}

/// `MatMulBlockQuantizedFp8Weight` by a weight of `n` rows of `k` codes, in
/// blocks of `block`, over floats held in `element`, rounded to E4M3 in units of
/// `unit` where it is given. onnxruntime computes it on CUDA alone, so it runs
/// the product by the weight the documentation gives.
fn fp8(
    a: T,
    [k, n, block]: [i64; 3],
    element: i32,
    unit: Option<f64>,
    bias: bool,
    attrs: &[(&str, Attr)],
) -> Spec {
    // Every exponent, of either sign, and no NaN.
    let codes: Vec<u8> = (0..(k * n) as usize)
        .map(|at| (at * 37 % 256) as u8)
        .map(|code| if code & 127 > 96 { code - 48 } else { code })
        .collect();
    let blocks = (k + block - 1) / block;
    let units = scales(&[n, blocks]);
    let of_block = units.values.clone().expect("the scales are given");
    let mut weight = vec![0.0; codes.len()];
    for (at, code) in codes.iter().enumerate() {
        let (row, column) = (at as i64 / k, at as i64 % k);
        let unit = of_block.floats()[(row * blocks + column / block) as usize];
        weight[(column * n + row) as usize] = e4m3(*code) * unit;
    }
    let spelled: Vec<i64> = codes.iter().map(|code| i64::from(*code)).collect();
    let mut inits = vec![
        ("B", integers(FLOAT8E4M3FN, &[n, k], &spelled)),
        ("L", units),
    ];
    let mut held = vec![("W", floats(&[k, n], &weight))];
    let mut inputs = vec![("A", a)];
    let mut nodes = Vec::new();
    let mut last = "WA";
    if let Some(unit) = unit {
        inits.push(("U", floats(&[], &[unit])));
        held.push(("U", floats(&[], &[unit])));
        nodes.extend([
            node("Div", &["WA", "U"], &["D"], &[]),
            node("Cast", &["D"], &["E"], &[to(FLOAT8E4M3FN)]),
            node("Cast", &["E"], &["F"], &[to(FLOAT)]),
            node("Mul", &["F", "U"], &["G"], &[]),
        ]);
        last = "G";
    }
    nodes.push(node("MatMul", &[last, "W"], &["P"], &[]));
    last = "P";
    if bias {
        inputs.push(("C", float(&[n])));
        nodes.push(node("Add", &["P", "WC"], &["Q"], &[]));
        last = "Q";
    }
    nodes.push(node("Cast", &[last], &["R"], &[to(element)]));
    nodes.push(node("Cast", &["R"], &["Y"], &[to(FLOAT)]));
    let rounds = if unit.is_some() { "U" } else { "" };
    let operands = ["A", "B", "L", rounds, if bias { "C" } else { "" }];
    let given = operands.iter().rposition(|n| !n.is_empty()).unwrap_or(0) + 1;
    let op = "com.microsoft.MatMulBlockQuantizedFp8Weight";
    let case = Spec::new(&inputs, one(op, &operands[..given], attrs))
        .inits(&inits)
        // The first that casts a float 8.
        .opset(19)
        .microsoft();
    held_in(case, |_| element, &held, &nodes)
}

fn fp8_weights(add: &mut impl FnMut(&str, Spec)) {
    let blocks_of_4 = [("block_size", i(4))];
    let sizes = [10, 3, 4];
    let mut of = |name: &str, dims: &[i64], element, unit, bias| {
        let case = fp8(float(dims), sizes, element, unit, bias, &blocks_of_4);
        add(name, case);
    };
    of("Fp8Weight", &[2, 10], FLOAT16, None, false);
    of("Fp8WeightBias", &[2, 2, 10], BFLOAT16, None, true);
    // Past the greatest float of E4M3, and below its least normal one.
    of("Fp8WeightRounded", &[2, 10], FLOAT16, Some(0.005), false);
    of(
        "Fp8WeightRoundedSmall",
        &[2, 10],
        FLOAT16,
        Some(100.0),
        true,
    );
    add(
        "Fp8WeightDefaultBlock",
        fp8(float(&[1, 130]), [130, 2, 128], FLOAT16, None, false, &[]),
    );
}

/// `GatherBlockQuantized` of a table of the bytes `table`, codes of `bits` in
/// blocks of `block`, by the scales `steps` and the packed zero points `zeros`,
/// an empty shape for none, at indices counting from the end and past it. The
/// node takes the attributes `more` too.
pub(super) fn gathered(
    table: &[i64],
    [bits, block]: [i64; 2],
    steps: &[i64],
    zeros: &[i64],
    more: &[(&str, Attr)],
) -> Spec {
    let mut inits = vec![("D", bytes(table, 3)), ("W", scales(steps))];
    let mut operands = vec!["D", "I", "W"];
    if !zeros.is_empty() {
        inits.push(("Z", bytes(zeros, 4)));
        operands.push("Z");
    }
    let mut attrs = vec![("bits", i(bits)), ("block_size", i(block))];
    attrs.extend(more.iter().cloned());
    Spec::new(
        &[("I", int64(&[2, 2], &[4, -1, 0, 7]))],
        one("com.microsoft.GatherBlockQuantized", &operands, &attrs),
    )
    .inits(&inits)
    .microsoft()
}

fn gathered_tables(add: &mut impl FnMut(&str, Spec)) {
    let last = [("quantize_axis", i(-1))];
    let nibbles = gathered(&[5, 3, 20], [4, 32], &[5, 3, 2], &[5, 3, 1], &last);
    add("GatherBlocksOfThreeAxes", nibbles);
    let crumbs = gathered(&[5, 2, 2, 5], [2, 16], &[5, 2, 2, 2], &[], &last);
    add("GatherBlocksOfFourAxes", crumbs);
    let bytes = gathered(&[5, 2, 20], [8, 16], &[5, 2, 2], &[5, 2, 2], &last);
    add("GatherBlocksOfHalfScales", over_halves(bytes, &["W"]));
}
