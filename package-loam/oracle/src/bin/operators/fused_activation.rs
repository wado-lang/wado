//! The cases of onnxruntime's activations fused with what is around them. It
//! computes none of them on its CPU, so each runs the nodes its definition
//! writes out.

use loam_oracle::model::{Attr, FLOAT, FLOAT16, Node, node};

use super::contrib_attention::small;
use super::gate::gating;
use super::{Spec, T, defined, f, float, floats, i, int64, ints, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    biased(add);
    dropouts(add);
    softmaxes(add);
    gated(add);
    router_projections(add);
    group_norms(add);
}

/// The case `name` of `case`, and the one over halves, by `nodes`.
fn both(
    add: &mut impl FnMut(&str, Spec),
    name: &str,
    case: &Spec,
    inits: &[(&str, T)],
    nodes: &[Node],
) {
    add(name, defined(case.clone(), false, inits, nodes));
    add(
        &format!("{name}Half"),
        defined(case.clone(), true, inits, nodes),
    );
}

fn biased(add: &mut impl FnMut(&str, Spec)) {
    let fed = vec![float(&[2, 3, 4]), float(&[4]), small(&[2, 3, 4])];
    both(
        add,
        "BiasAdd",
        &gating("BiasAdd", fed, &[], 0),
        &[],
        &[
            node("Add", &["WA", "WB"], &["S"], &[]),
            node("Add", &["S", "WC"], &["M"], &[]),
        ],
    );
    both(
        add,
        "BiasSplitGelu",
        &gating(
            "BiasSplitGelu",
            vec![float(&[2, 3, 6]), small(&[6])],
            &[],
            0,
        ),
        &[],
        &[
            node("Add", &["WA", "WB"], &["S"], &[]),
            node("Split", &["S"], &["L", "R"], &[("axis", i(2))]),
            node("com.microsoft.Gelu", &["R"], &["G"], &[]),
            node("Mul", &["L", "G"], &["M"], &[]),
        ],
    );
    let fed = vec![small(&[2, 3, 4]), float(&[4, 2]), small(&[2])];
    both(
        add,
        "GemmFastGelu",
        &gating("GemmFastGelu", fed, &[], 0),
        &[],
        &[
            node("MatMul", &["WA", "WB"], &["P"], &[]),
            node("Add", &["P", "WC"], &["S"], &[]),
            node("com.microsoft.FastGelu", &["S"], &["M"], &[]),
        ],
    );
}

fn dropouts(add: &mut impl FnMut(&str, Spec)) {
    let seed = [("seed", i(7))];
    let fed = || vec![float(&[2, 3]), small(&[3]), small(&[2, 3])];
    let summed = [
        node("Add", &["WA", "WB"], &["S"], &[]),
        node("Add", &["S", "WC"], &["M"], &[]),
    ];
    add(
        "BiasDropout",
        defined(gating("BiasDropout", fed(), &seed, 0), false, &[], &summed),
    );
    let mut mask = gating("BiasDropout", fed(), &[], 0);
    mask.nodes[0].outputs = vec!["R".into(), "K".into()];
    mask.nodes.push(node("Cast", &["K"], &["Y"], &[to(FLOAT)]));
    add(
        "BiasDropoutMask",
        defined(
            mask,
            false,
            &[("ONES", floats(&[2, 3], &[1.0; 6]))],
            &[node("Identity", &["ONES"], &["M"], &[])],
        ),
    );
    let fed = vec![float(&[2, 3]), small(&[2, 3])];
    add(
        "BitmaskBiasDropout",
        defined(
            gating("BitmaskBiasDropout", fed, &seed, 0),
            false,
            &[],
            &[node("Add", &["WA", "WB"], &["M"], &[])],
        ),
    );
    add(
        "BitmaskDropout",
        defined(
            gating("BitmaskDropout", vec![float(&[2, 3])], &seed, 0),
            false,
            &[],
            &[node("Identity", &["WA"], &["M"], &[])],
        ),
    );
}

fn softmaxes(add: &mut impl FnMut(&str, Spec)) {
    for (name, axis, inner, bias, whole, rows) in [
        (
            "BiasSoftmax",
            3,
            0,
            &[4, 5][..],
            [1, 1, 4, 5],
            [2, 3, 4, -1],
        ),
        (
            "BiasSoftmaxInner",
            -1,
            1,
            &[2, 5],
            [2, 1, 1, 5],
            [2, 3, 4, -1],
        ),
        (
            "BiasSoftmaxWide",
            2,
            1,
            &[2, 1, 4, 5],
            [2, 1, 4, 5],
            [2, 3, -1, 1],
        ),
    ] {
        let attrs = [("axis", i(axis)), ("is_inner_broadcast", i(inner))];
        let fed = vec![float(&[2, 3, 4, 5]), small(bias)];
        let inits = [
            ("BS", int64(&[4], &whole)),
            ("ROWS", int64(&[4], &rows)),
            ("AS", int64(&[4], &[2, 3, 4, 5])),
        ];
        // A reshape to one column more keeps the row on the third axis.
        let last = if rows[3] == 1 { 2 } else { 3 };
        both(
            add,
            name,
            &gating("BiasSoftmax", fed, &attrs, 0),
            &inits,
            &[
                node("Reshape", &["WB", "BS"], &["BR"], &[]),
                node("Add", &["WA", "BR"], &["S"], &[]),
                node("Reshape", &["S", "ROWS"], &["SR"], &[]),
                node("Softmax", &["SR"], &["C"], &[("axis", i(last))]),
                node("Reshape", &["C", "AS"], &["M"], &[]),
            ],
        );
    }
}

/// `M`, `G * Sigmoid(activation_alpha * G) * (L + activation_beta)` of `G` and
/// `L` clamped to 1.5, by an `activation_alpha` of 0.7 and an `activation_beta`
/// of 0.5, whose activation is rounded to a half where `rounded`.
fn swiglu_nodes(rounded: bool) -> Vec<Node> {
    let to_half = to(if rounded { FLOAT16 } else { FLOAT });
    vec![
        node("Min", &["G", "MOST"], &["GC"], &[]),
        node("Clip", &["L", "LEAST", "MOST"], &["LC"], &[]),
        node("Mul", &["GC", "ALPHA"], &["GA"], &[]),
        node("Sigmoid", &["GA"], &["GS"], &[]),
        node("Mul", &["GC", "GS"], &["T"], &[]),
        node("Cast", &["T"], &["TH"], &[to_half]),
        node("Cast", &["TH"], &["TW"], &[to(FLOAT)]),
        node("Add", &["LC", "BETA"], &["LB"], &[]),
        node("Mul", &["TW", "LB"], &["M"], &[]),
    ]
}

fn swiglu_attrs(limit: f64) -> [(&'static str, Attr); 3] {
    [
        ("activation_alpha", f(0.7)),
        ("activation_beta", f(0.5)),
        ("limit", f(limit)),
    ]
}

fn swiglu_inits() -> [(&'static str, T); 4] {
    [
        ("MOST", floats(&[], &[1.5])),
        ("LEAST", floats(&[], &[-1.5])),
        ("ALPHA", floats(&[], &[0.7])),
        ("BETA", floats(&[], &[0.5])),
    ]
}

fn gated(add: &mut impl FnMut(&str, Spec)) {
    let apart = [
        node("Identity", &["WA"], &["G"], &[]),
        node("Identity", &["WB"], &["L"], &[]),
    ];
    let split = node("Split", &["WA"], &["G", "L"], &[("axis", i(1))]);
    let two = || vec![float(&[2, 4]), small(&[2, 4])];
    let attrs = swiglu_attrs(1.5);
    let inits = swiglu_inits();
    both(
        add,
        "ContribSwiGLU",
        &gating("SwiGLU", two(), &attrs, 0),
        &inits,
        &[&apart[..], &swiglu_nodes(false)].concat(),
    );
    both(
        add,
        "ContribSwiGLUHalves",
        &gating("SwiGLU", vec![float(&[2, 8])], &attrs, 0),
        &inits,
        &[&[split][..], &swiglu_nodes(false)].concat(),
    );
    let rounded = [&attrs[..], &[("round_activation", i(1))]].concat();
    add(
        "ContribSwiGLURounded",
        defined(
            gating("SwiGLU", two(), &rounded, 0),
            true,
            &inits,
            &[&apart[..], &swiglu_nodes(true)].concat(),
        ),
    );
    add(
        "ContribSwiGLUDefaults",
        defined(
            gating("SwiGLU", two(), &[("activation_alpha", f(1.0))], 0),
            false,
            &[],
            &[
                node("Sigmoid", &["WA"], &["GS"], &[]),
                node("Mul", &["WA", "GS"], &["T"], &[]),
                node("Mul", &["T", "WB"], &["M"], &[]),
            ],
        ),
    );
}

fn router_projections(add: &mut impl FnMut(&str, Spec)) {
    let attrs = [&swiglu_attrs(1.5)[..], &[("router_size", i(2))]].concat();
    let sizes = [("N", int64(&[3], &[2, 3, 3]))];
    let inits = [&swiglu_inits()[..], &sizes].concat();
    for half in [false, true] {
        let element = to(if half { FLOAT16 } else { FLOAT });
        let product = [
            node("MatMul", &["WA", "WB"], &["P"], &[]),
            node("Cast", &["P"], &["PH"], std::slice::from_ref(&element)),
            node("Cast", &["PH"], &["PW"], &[to(FLOAT)]),
            node("Split", &["PW", "N"], &["Z", "G", "L"], &[("axis", i(2))]),
        ];
        let logits = [node("Identity", &["Z"], &["M"], &[])];
        for (name, output, rest) in [
            ("RouterGateUpProjRouter", 0, logits.to_vec()),
            ("RouterGateUpProj", 1, swiglu_nodes(false)),
        ] {
            let fed = vec![small(&[2, 3, 4]), float(&[4, 8])];
            let mut case = gating("RouterGateUpProj", fed, &attrs, output);
            if output == 0 {
                case.nodes[0].outputs = vec!["Y".into(), "O".into()];
            }
            let suffix = if half { "Half" } else { "" };
            add(
                &format!("{name}{suffix}"),
                defined(case, half, &inits, &[&product[..], &rest].concat()),
            );
        }
    }
}

/// `M`, the 4 channels of `X`, `[2, 4, 3, 2]`, normalized in 2 groups, scaled by
/// `WB` and shifted by `WC`, through a `Swish` where `silu`.
fn grouped(silu: bool) -> Vec<Node> {
    let across = [("axes", ints(&[2]))];
    let mut nodes = vec![
        node("Reshape", &["X", "GROUPS"], &["XG"], &[]),
        node("ReduceMean", &["XG"], &["MEAN"], &across),
        node("Sub", &["XG", "MEAN"], &["XC"], &[]),
        node("Mul", &["XC", "XC"], &["XS"], &[]),
        node("ReduceMean", &["XS"], &["VAR"], &across),
        node("Add", &["VAR", "SMALL"], &["VE"], &[]),
        node("Sqrt", &["VE"], &["DEV"], &[]),
        node("Div", &["XC", "DEV"], &["XN"], &[]),
        node("Reshape", &["XN", "SECOND"], &["XR"], &[]),
        node("Reshape", &["WB", "EACH"], &["GAMMA"], &[]),
        node("Reshape", &["WC", "EACH"], &["BETA"], &[]),
        node("Mul", &["XR", "GAMMA"], &["XM"], &[]),
        node("Add", &["XM", "BETA"], &["LINE"], &[]),
    ];
    if silu {
        nodes.push(node("Sigmoid", &["LINE"], &["OPEN"], &[]));
        nodes.push(node("Mul", &["LINE", "OPEN"], &["Z"], &[]));
    } else {
        nodes.push(node("Identity", &["LINE"], &["Z"], &[]));
    }
    nodes
}

fn group_norms(add: &mut impl FnMut(&str, Spec)) {
    let inits = [
        ("GROUPS", int64(&[3], &[2, 2, 12])),
        ("SECOND", int64(&[4], &[2, 4, 3, 2])),
        ("EACH", int64(&[4], &[1, 4, 1, 1])),
        ("SMALL", floats(&[], &[0.03])),
    ];
    let attrs = |last: bool, silu: bool| {
        let mut attrs = vec![
            ("activation", i(i64::from(silu))),
            ("epsilon", f(0.03)),
            ("groups", i(2)),
        ];
        if !last {
            attrs.push(("channels_last", i(0)));
        }
        attrs
    };
    // `from` is what the operator is given, as `[batch, channels, ...]` in `to`.
    let second = |from: &str, to: &str, last: bool| {
        let order = if last { [0, 3, 1, 2] } else { [0, 1, 2, 3] };
        node("Transpose", &[from], &[to], &[("perm", ints(&order))])
    };
    let back = |from: &str, last: bool| {
        let order = if last { [0, 2, 3, 1] } else { [0, 1, 2, 3] };
        node("Transpose", &[from], &["M"], &[("perm", ints(&order))])
    };
    let dims = |last: bool| if last { [2, 3, 2, 4] } else { [2, 4, 3, 2] };
    for (name, last, silu) in [("GroupNorm", true, false), ("GroupNormFirst", false, true)] {
        let fed = vec![float(&dims(last)), small(&[4]), float(&[4])];
        let nodes = [
            &[second("WA", "X", last)][..],
            &grouped(silu),
            &[back("Z", last)],
        ]
        .concat();
        let case = gating("GroupNorm", fed, &attrs(last, silu), 0);
        both(add, name, &case, &inits, &nodes);
    }
    for (name, last, skip, sum) in [
        ("SkipGroupNorm", true, &[2, 3, 2, 4][..], false),
        ("SkipGroupNormSpread", true, &[2, 1, 1, 4], false),
        ("SkipGroupNormEach", true, &[2, 4], false),
        ("SkipGroupNormFirst", false, &[2, 4, 1, 1], false),
        ("SkipGroupNormSum", true, &[2, 4], true),
    ] {
        let fed = vec![
            float(&dims(last)),
            small(&[4]),
            float(&[4]),
            small(skip),
            small(&[4]),
        ];
        let case = gating("SkipGroupNorm", fed, &attrs(last, true), usize::from(sum));
        let whole = match skip {
            [n, c] => [*n, 1, 1, *c],
            _ => [skip[0], skip[1], skip[2], skip[3]],
        };
        let inits = [&inits[..], &[("WHOLE", int64(&[4], &whole))]].concat();
        let mut nodes = vec![
            second("WA", "XA", last),
            node("Reshape", &["WD", "WHOLE"], &["DW"], &[]),
            second("DW", "XD", last),
            node("Add", &["XA", "XD"], &["XAD"], &[]),
            node("Reshape", &["WE", "EACH"], &["XE"], &[]),
            node("Add", &["XAD", "XE"], &["X"], &[]),
        ];
        if sum {
            nodes.push(back("X", last));
        } else {
            nodes.extend(grouped(true));
            nodes.push(back("Z", last));
        }
        add(name, defined(case, false, &inits, &nodes));
    }
}
