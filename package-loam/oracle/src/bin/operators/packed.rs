//! The cases of onnxruntime's operators over sequences packed along one axis.
//! onnxruntime computes them on a device alone, so each case runs what its
//! documentation says of the padded batch, or of each sequence.

use loam_oracle::model::{Attr, FLOAT, FLOAT16, INT32, Node, node};

use super::contrib_attention::small;
use super::{Oracle, Spec, T, f, float, floats, i, int32, int64, integers, named, s, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    attentions(add);
    convolutions(add);
    moving_convolutions(add);
}

/// Where each of three sequences of 1, 2 and 4 tokens starts, and the last ends.
const BOUNDS: [i64; 4] = [0, 1, 3, 7];

/// Where the 7 tokens lie in a batch padded to 4 tokens each, and then where its
/// padding does.
const PLACES: [i64; 12] = [0, 4, 5, 8, 9, 10, 11, 1, 2, 3, 6, 7];

/// `Packed{by}`, which reads each of `rows`, a name and the elements of a token,
/// as `by` over them padded. `after` names what either reads past the rows,
/// whose tensors `held` gives: `O` and `C` tell the one where the tokens lie, and
/// `L` the other how many there are.
fn padded(
    by: &str,
    rows: &[(&str, i64)],
    after: [&[&str]; 2],
    held: &[(&str, T)],
    attrs: &[(&str, Attr)],
) -> Spec {
    let fed: Vec<(&str, T)> = rows
        .iter()
        .map(|(n, width)| (*n, small(&[7, *width])))
        .collect();
    let mut nodes = Vec::new();
    let mut own = Vec::new();
    let mut whole = Vec::new();
    for (name, width) in rows {
        let [zeros, shape, flat, batch] = ["Z", "S", "F", "W"].map(|p| format!("{p}{name}"));
        nodes.extend([
            node("Expand", &["ZERO", &shape], &[&zeros], &[]),
            node("ScatterND", &[&zeros, "OWN", name], &[&flat], &[]),
            node("Reshape", &[&flat, "BATCH"], &[&batch], &[]),
        ]);
        own.push((shape, int64(&[2], &[12, *width])));
        whole.push(batch);
    }
    let attrs = [&[("num_heads", i(2))], attrs].concat();
    let mut read: Vec<&str> = whole.iter().map(String::as_str).collect();
    read.extend(after[1]);
    nodes.extend([
        node(&format!("com.microsoft.{by}"), &read, &["YW"], &attrs),
        node("Reshape", &["YW", "ROWS"], &["YF"], &[]),
        node("GatherND", &["YF", "OWN"], &["Y"], &[]),
    ]);
    let mut own: Vec<(&str, T)> = own.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
    own.extend([
        ("ZERO", floats(&[], &[0.0])),
        ("OWN", int64(&[7, 1], &PLACES[..7])),
        ("BATCH", int64(&[3], &[3, 4, -1])),
        ("ROWS", int64(&[2], &[12, 4])),
        ("L", integers(INT32, &[3], &[1, 2, 4])),
    ]);
    let mut operands: Vec<&str> = rows.iter().map(|(n, _)| *n).collect();
    operands.extend(after[0]);
    let mut inits = held.to_vec();
    inits.extend([
        ("O", integers(INT32, &[3, 4], &PLACES)),
        ("C", integers(INT32, &[4], &BOUNDS)),
    ]);
    let only = node(
        &format!("com.microsoft.Packed{by}"),
        &operands,
        &["Y"],
        &attrs,
    );
    Spec::new(&fed, vec![only])
        .inits(&inits)
        .microsoft()
        .by(&own, nodes)
}

fn attentions(add: &mut impl FnMut(&str, Spec)) {
    let weights = [("W", small(&[5, 12])), ("B", small(&[12]))];
    let rows = [("A", 5)];
    let plain = [&["W", "B", "O", "C"][..], &["W", "B", "L"]];
    let scale = [("scale", f(0.4))];
    add(
        "PackedAttention",
        padded("Attention", &rows, plain, &weights, &[]),
    );
    add(
        "PackedAttentionScale",
        padded("Attention", &rows, plain, &weights, &scale),
    );
    let beside = [&["W", "B", "O", "C", "E"][..], &["W", "B", "L", "", "E"]];
    let held = [&weights[..], &[("E", small(&[3, 2, 4, 4]))]].concat();
    add(
        "PackedAttentionAdded",
        padded("Attention", &rows, beside, &held, &[]),
    );

    let by = "MultiHeadAttention";
    let plain = [&["", "O", "C"][..], &["", "L"]];
    let given = padded(by, &[("Q", 6), ("K", 6), ("V", 4)], plain, &[], &[]);
    add("PackedMultiHeadAttention", given);
    add(
        "PackedMultiHeadAttentionBias",
        padded(
            by,
            &[("Q", 6), ("K", 6), ("V", 4)],
            [&["B", "O", "C", "E"], &["B", "L", "E"]],
            &[("B", small(&[16])), ("E", small(&[1, 1, 4, 4]))],
            &scale,
        ),
    );
    // A fill of a score's size, which shows that it is added. It lets a padding
    // key weigh, so there is no bias, which the documentation does not say
    // whether such a key has.
    add(
        "PackedMultiHeadAttentionFill",
        padded(
            by,
            &[("Q", 6), ("K", 6), ("V", 4)],
            plain,
            &[],
            &[("mask_filter_value", f(-1.5))],
        ),
    );
    // "packed qkv with shape (token_count, num_heads, 3, head_size)", whose
    // parts the oracle takes apart.
    let apart = padded(by, &[("Q", 4), ("K", 4), ("V", 4)], plain, &[], &[]);
    let Some(Oracle {
        inits: Some(inits),
        nodes: Some(nodes),
        ..
    }) = apart.oracle.clone()
    else {
        panic!("a padded case runs its definition");
    };
    let mut split = vec![node(
        "Split",
        &["QKV", "ONES"],
        &["QS", "KS", "VS"],
        &[("axis", i(2))],
    )];
    split.extend(
        [("QS", "Q"), ("KS", "K"), ("VS", "V")]
            .map(|(part, rows)| node("Reshape", &[part, "TOKENS"], &[rows], &[])),
    );
    let own = named(&[
        ("ONES", int64(&[3], &[1, 1, 1])),
        ("TOKENS", int64(&[2], &[7, 4])),
    ]);
    add(
        "PackedMultiHeadAttentionPacked",
        Spec {
            inputs: named(&[("QKV", small(&[7, 2, 3, 2]))]),
            nodes: vec![node(
                "com.microsoft.PackedMultiHeadAttention",
                &["QKV", "", "", "", "O", "C"],
                &["Y"],
                &[("num_heads", i(2))],
            )],
            oracle: Some(Oracle {
                inits: Some([inits, own].concat()),
                nodes: Some([split, nodes].concat()),
                ..Oracle::default()
            }),
            ..apart
        },
    );
}

/// `VarlenCausalConvWithState` of 2 channels, whose kernels have 3 taps
/// `dilation` apart. The case checks the output `checked`.
fn convolved(dilation: i64, biased: bool, activated: bool, checked: usize) -> Spec {
    let before = 2 * dilation;
    let mut inputs = vec![("A", float(&[7, 2])), ("P", float(&[3, 2, before]))];
    let mut attrs = vec![("dilation", i(dilation))];
    let mut operands = vec!["A", "W", "C", if biased { "B" } else { "" }, "P"];
    if activated {
        inputs.push(("R", float(&[7, 2])));
        operands.extend(["", "", "", "R"]);
        attrs.extend([
            ("activation", s("silu")),
            ("output_scale", f(0.5)),
            ("skip_connection", i(1)),
        ]);
    }
    let conv = [("group", i(2)), ("dilations", Attr::Ints(vec![dilation]))];
    let mut nodes: Vec<Node> = Vec::new();
    let mut parts = Vec::new();
    let mut inits = vec![("ONE".to_string(), int64(&[1], &[1]))];
    let swapped = [("perm", Attr::Ints(vec![0, 2, 1]))];
    for at in 0..3 {
        let n = |name: &str| format!("{name}{at}");
        let index = i64::try_from(at).expect("a request");
        inits.push((n("FROM"), int64(&[1], &[BOUNDS[at]])));
        inits.push((n("TO"), int64(&[1], &[BOUNDS[at + 1]])));
        inits.push((n("I"), int64(&[1], &[index])));
        inits.push((n("TAIL"), int64(&[1], &[-before])));
        nodes.extend([
            node("Slice", &["A", &n("FROM"), &n("TO")], &[&n("OWN")], &[]),
            node("Transpose", &[&n("OWN")], &[&n("T")], &[]),
            node("Gather", &["P", &n("I")], &[&n("PAST")], &[]),
            node("Unsqueeze", &[&n("T"), "ZERO"], &[&n("TU")], &[]),
            node(
                "Concat",
                &[&n("PAST"), &n("TU")],
                &[&n("J")],
                &[("axis", i(2))],
            ),
        ]);
        if checked == 1 {
            nodes.push(node(
                "Slice",
                &[&n("J"), &n("TAIL"), "END", "TWO"],
                &[&n("Z")],
                &[],
            ));
        } else {
            let mut read = vec![n("J"), "W".to_string()];
            if biased {
                read.push("B".to_string());
            }
            let read: Vec<&str> = read.iter().map(String::as_str).collect();
            nodes.push(node("Conv", &read, &[&n("CV")], &conv));
            nodes.push(node("Transpose", &[&n("CV")], &[&n("CT")], &swapped));
            nodes.push(node("Squeeze", &[&n("CT"), "ZERO"], &[&n("Z")], &[]));
        }
        parts.push(n("Z"));
    }
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    let joined = if activated { "SUM" } else { "Y" };
    nodes.push(node("Concat", &parts, &[joined], &[("axis", i(0))]));
    if activated {
        nodes.extend([
            node("Add", &["SUM", "A"], &["SK"], &[]),
            node("Mul", &["SK", "HALF"], &["SC"], &[]),
            node("Sigmoid", &["SC"], &["SG"], &[]),
            node("Mul", &["SC", "SG"], &["AC"], &[]),
            node("Add", &["AC", "R"], &["Y"], &[]),
        ]);
    }
    let mut own: Vec<(&str, T)> = inits.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
    own.extend([
        ("ZERO", int64(&[1], &[0])),
        ("TWO", int64(&[1], &[2])),
        ("END", int64(&[1], &[i64::MAX])),
        ("HALF", floats(&[], &[0.5])),
    ]);
    Spec::new(
        &inputs,
        vec![node(
            "com.microsoft.VarlenCausalConvWithState",
            &operands,
            [&["Y", "S"][..], &["Z", "Y"]][checked],
            &attrs,
        )],
    )
    .inits(&[
        ("W", floats(&[2, 1, 3], &[0.5, -1.0, 0.75, 1.5, 0.25, -0.5])),
        ("C", integers(INT32, &[4], &BOUNDS)),
        ("B", floats(&[2], &[0.5, -1.25])),
    ])
    .microsoft()
    .by(&own, nodes)
}

fn convolutions(add: &mut impl FnMut(&str, Spec)) {
    for (name, dilation, biased, activated, checked) in [
        ("", 1, false, false, 0),
        ("All", 2, true, true, 0),
        ("State", 1, false, false, 1),
        // Longer than every sequence but the last.
        ("StateDilated", 2, false, false, 1),
    ] {
        add(
            &format!("VarlenCausalConv{name}"),
            convolved(dilation, biased, activated, checked),
        );
    }
    add("VarlenCausalConvCapture", captured());
    let state = convolved(1, false, false, 1);
    add("VarlenCausalConvSharedState", sharing(state, 1));
    add("VarlenCausalConvSharedCapture", sharing(captured(), 2));
    add(
        "VarlenCausalConvSharedOutput",
        sharing(convolved(1, false, false, 0), 0),
    );
}

/// `spec`, whose state holds 2 channels as the last of 5 that several
/// convolutions share. The case checks the output `checked`.
fn sharing(mut spec: Spec, checked: usize) -> Spec {
    let own = spec
        .inputs
        .iter_mut()
        .find(|(name, _)| name == "P")
        .expect("a convolution is given its state");
    let before = own.1.dims[2];
    let held = [3, 5, before];
    *own = ("STATES".to_string(), float(&held));
    let carriers = [("FINAL", float(&held)), ("UPDATE", float(&[3, 3, 5]))];
    let convolution = &mut spec.nodes[0];
    convolution.inputs.resize(11, String::new());
    convolution.inputs[4] = "STATES".to_string();
    convolution.inputs[9] = "FINAL".to_string();
    if checked == 2 {
        convolution.inputs[10] = "UPDATE".to_string();
    }
    convolution.attrs.extend([
        ("state_slice_offset".to_string(), i(3)),
        ("total_state_channels".to_string(), i(5)),
    ]);
    let used = if checked == 2 { 2 } else { 1 };
    spec.inputs.extend(named(&carriers[..used]));

    let Some(Oracle {
        inits: Some(inits),
        nodes: Some(nodes),
        ..
    }) = &mut spec.oracle
    else {
        panic!("a convolution runs its definition");
    };
    let axis = i64::try_from(checked).expect("an output").max(1);
    inits.extend(named(&[
        ("FIRST", int64(&[1], &[0])),
        ("THIRD", int64(&[1], &[3])),
        ("FIFTH", int64(&[1], &[5])),
        ("CHANNELS", int64(&[1], &[1])),
        ("ACROSS", int64(&[1], &[axis])),
    ]));
    nodes.insert(
        0,
        node(
            "Slice",
            &["STATES", "THIRD", "FIFTH", "CHANNELS"],
            &["P"],
            &[],
        ),
    );
    if checked != 0 {
        nodes.last_mut().expect("a definition").outputs = vec!["OWN".to_string()];
        nodes.extend([
            node(
                "Slice",
                &[carriers[checked - 1].0, "FIRST", "THIRD", "ACROSS"],
                &["EARLIER"],
                &[],
            ),
            node("Concat", &["EARLIER", "OWN"], &["Y"], &[("axis", i(axis))]),
        ]);
    }
    spec
}

/// The `state_update` of `VarlenCausalConvWithState`. The first request has
/// fewer tokens than it asks for, the second asks for fewer than it has, and the
/// third for more than the capacity.
fn captured() -> Spec {
    let taken = [[1, 0, 0], [1, 0, 0], [1, 1, 1]].concat();
    let places = [[0, 0, 0], [1, 0, 0], [3, 4, 5]].concat();
    Spec::new(
        &[("A", float(&[7, 2])), ("P", float(&[3, 2, 2]))],
        vec![node(
            "com.microsoft.VarlenCausalConvWithState",
            &["A", "W", "C", "", "P", "N"],
            &["Z", "S", "Y"],
            &[("state_update_capacity", i(3))],
        )],
    )
    .inits(&[
        ("W", floats(&[2, 1, 3], &[1.0; 6])),
        ("C", integers(INT32, &[4], &BOUNDS)),
        ("N", int32(&[3], &[5, 1, 9])),
    ])
    .microsoft()
    .by(
        &[
            ("AT", int64(&[3, 3], &places)),
            ("ONES", int64(&[3, 3, 1], &taken)),
        ],
        vec![
            node("Gather", &["A", "AT"], &["ROWS"], &[]),
            node("Cast", &["ONES"], &["KEPT"], &[to(FLOAT)]),
            node("Mul", &["ROWS", "KEPT"], &["Y"], &[]),
        ],
    )
}

/// How the kernel of a case moves.
#[derive(Clone, Copy)]
struct Moving {
    /// How many of the 2 channels each delta is for.
    shared: i64,
    /// Whether it computes in float16.
    half: bool,
    /// Whether the taps are the deltas' last axis.
    turned: bool,
    /// Whether it adds the input, scales the sum and adds a residual.
    scaled: bool,
}

/// The nodes that write `x`, rounded to `element`, as `into`, in float.
fn rounded(x: &str, into: &str, element: i32) -> [Node; 2] {
    let held = format!("{into}ROUNDED");
    [
        node("Cast", &[x], &[&held], &[to(element)]),
        node("Cast", &[&held], &[into], &[to(FLOAT)]),
    ]
}

/// `VarlenCausalConvWithState` whose kernel of 2 taps moves by the second and
/// third of 3 projected ones. Each step rounds, as the documentation says.
fn moved(by: Moving) -> Spec {
    let groups = 2 / by.shared;
    let deltas = if by.turned {
        [7, groups, 3]
    } else {
        [7, 3, groups]
    };
    let mut fed = vec![
        ("A", float(&[7, 2])),
        ("P", float(&[3, 2, 1])),
        ("D", float(&deltas)),
        ("M", floats(&[7, 1], &[1.0, 0.0, 0.5, 1.0, 0.0, 1.0, 0.75])),
    ];
    let element = if by.half { FLOAT16 } else { FLOAT };
    let mut run = Vec::new();
    let mut nodes = Vec::new();
    for name in ["A", "P", "D", "M", "W"] {
        nodes.extend(rounded(name, &format!("{name}R"), element));
        run.push(node(
            "Cast",
            &[name],
            &[&format!("G{name}")],
            &[to(element)],
        ));
    }
    let mut operands = vec!["GA", "GW", "C", "", "GP", "", "GD", "GM"];
    let mut attrs = vec![("delta_offset", i(1)), ("group_size", i(by.shared))];
    if by.turned {
        attrs.push(("delta_layout", s("group_major")));
    }
    if by.scaled {
        fed.push(("R", float(&[7, 2])));
        operands.push("R");
        attrs.extend([("skip_connection", i(1)), ("output_scale", f(0.5))]);
    }
    run.push(node(
        "com.microsoft.VarlenCausalConvWithState",
        &operands,
        &["GY", "GS"],
        &attrs,
    ));
    run.push(node("Cast", &["GY"], &["Y"], &[to(FLOAT)]));

    let taps = [("axis", i(if by.turned { 2 } else { 1 }))];
    nodes.extend([
        node("Reshape", &["PR", "ROWS"], &["PAST"], &[]),
        node("Concat", &["PAST", "AR"], &["ALL"], &[("axis", i(0))]),
        node("Gather", &["ALL", "BEFORE"], &["LAST"], &[]),
    ]);
    for (tap, delta, x) in [("ONE", "ONE", "AR"), ("ZERO", "TWO", "LAST")] {
        let n = |name: &str| format!("{name}{tap}");
        nodes.extend([
            node("Gather", &["WR", tap], &[&n("BASE")], &[("axis", i(2))]),
            node("Reshape", &[&n("BASE"), "ROW"], &[&n("B")], &[]),
            node("Gather", &["DR", delta], &[&n("DELTA")], &taps),
            node("Add", &[&n("B"), &n("DELTA")], &[&n("SUM")], &[]),
        ]);
        nodes.extend(rounded(&n("SUM"), &n("K"), element));
        nodes.push(node("Mul", &[&n("K"), x], &[&n("XK")], &[]));
        nodes.extend(rounded(&n("XK"), &n("T"), element));
    }
    let sum = if by.scaled { "CONVOLVED" } else { "Y" };
    nodes.push(node("Mul", &["TZERO", "MR"], &["MASKED"], &[]));
    nodes.extend(rounded("MASKED", "OLD", element));
    nodes.push(node("Add", &["TONE", "OLD"], &["WHOLE"], &[]));
    nodes.extend(rounded("WHOLE", sum, element));
    if by.scaled {
        nodes.extend([
            node("Add", &[sum, "A"], &["SKIPPED"], &[]),
            node("Mul", &["SKIPPED", "HALF"], &["SCALED"], &[]),
            node("Add", &["SCALED", "R"], &["Y"], &[]),
        ]);
    }
    Spec::new(&fed, run)
        .inits(&[
            ("W", floats(&[2, 1, 2], &[0.3, -1.1, 0.7, 1.9])),
            ("C", integers(INT32, &[4], &BOUNDS)),
        ])
        .microsoft()
        .by(
            &[
                ("ROWS", int64(&[2], &[3, 2])),
                ("ROW", int64(&[2], &[1, 2])),
                // Of the three rows of the history and then the tokens.
                ("BEFORE", int64(&[7], &[0, 1, 4, 2, 6, 7, 8])),
                ("ZERO", int64(&[], &[0])),
                ("ONE", int64(&[], &[1])),
                ("TWO", int64(&[], &[2])),
                ("HALF", floats(&[], &[0.5])),
            ],
            nodes,
        )
}

fn moving_convolutions(add: &mut impl FnMut(&str, Spec)) {
    let plain = Moving {
        shared: 1,
        half: false,
        turned: false,
        scaled: false,
    };
    for (name, by) in [
        ("", plain),
        ("Shared", Moving { shared: 2, ..plain }),
        (
            "Half",
            Moving {
                half: true,
                ..plain
            },
        ),
        (
            "Turned",
            Moving {
                turned: true,
                ..plain
            },
        ),
        (
            "Scaled",
            Moving {
                scaled: true,
                ..plain
            },
        ),
    ] {
        add(&format!("VarlenCausalConvMoving{name}"), moved(by));
    }
}
