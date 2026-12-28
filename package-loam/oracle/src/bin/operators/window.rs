//! The cases of the operators that slide a window over the spatial axes, or undo
//! one that slid over them.

use loam_oracle::model::{Attr, INT64, node};

use super::{
    Elements, Named, Oracle, Spec, Values, count, defined, float, floats, i, int64, ints, named,
    one, only_operand, operand, over_halves, s,
};

/// A pool by 2 over 5 by 5 with `auto_pad = VALID` and `ceil_mode`: its extents are
/// "ceil((input - ((kernel - 1) * dilations + 1) + 1) / strides)", 2 each, where
/// onnxruntime gives 3.
fn valid_pool_exact(c: &Spec, given: &Named) -> Values {
    let (a, values) = only_operand(given);
    let mut data = Vec::new();
    for plane in values.floats().chunks(25) {
        for corner in [0, 2, 10, 12] {
            let window = [0, 1, 5, 6].map(|at| f64::from(plane[corner + at] as f32));
            data.push(match c.nodes[0].op.as_str() {
                "MaxPool" => window.into_iter().fold(f64::NEG_INFINITY, f64::max),
                "AveragePool" => window.iter().sum::<f64>() / 4.0,
                "LpPool" => window.iter().map(|v| v * v).sum::<f64>().sqrt(),
                other => panic!("{other} is no pool"),
            });
        }
    }
    Values {
        dims: vec![a.dims[0], a.dims[1], 2, 2],
        data: Elements::Float(data.iter().map(|y| f64::from(*y as f32)).collect()),
    }
}

/// `MaxUnpool` into 5 by 5, each index "linear, i.e. computed considering the
/// tensor as flattened 1-D tensor", which onnxruntime reads against the extents
/// the window implies.
fn unpool_exact(_: &Spec, given: &Named) -> Values {
    let (_, values) = operand(given, "A");
    let (_, indices) = operand(given, "I");
    let mut data = vec![0.0; 25];
    for (value, at) in values.floats().iter().zip(indices.ints()) {
        data[*at as usize] = *value;
    }
    Values {
        dims: vec![1, 1, 5, 5],
        data: Elements::Float(data),
    }
}

/// `ConvTranspose` of 3 by 3 by a 3 by 3 kernel and a stride of 2 into 6 by 5,
/// before opset 11: `If (auto_pads != SAME_UPPER): pads[start_i] =
/// total_padding[i]/2`, which are 0 of 1 and 1 of 2, where onnxruntime splits the
/// first as opset 11 does.
fn shaped_exact(_: &Spec, given: &Named) -> Values {
    let (_, x) = operand(given, "A");
    let (_, w) = operand(given, "W");
    let [x, w] = [x.floats(), w.floats()];
    let mut data = vec![0.0; 30];
    for at in 0..81 {
        let [row, col, k, l] = [at / 27, at / 9 % 3, at / 3 % 3, at % 3];
        let [y, z] = [2 * row + k, 2 * col + l];
        if y < 6 && (1..6).contains(&z) {
            data[y * 5 + z - 1] += x[row * 3 + col] * w[k * 3 + l];
        }
    }
    Values {
        dims: vec![1, 1, 6, 5],
        data: Elements::Float(data),
    }
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    pools(add);
    pooled_indices(add);
    transposed(add);
    deformed(add);
    images(add);
    causal(add);
    contrib_causal(add);
    replays(add);
}

/// onnxruntime's `CausalConvWithState` of 2 batches of 4 channels, each by its
/// own kernel of 3, whose output `Y` is the one `outputs` calls it.
fn convolved(
    x: &[i64],
    past: Option<&[i64]>,
    outputs: &[&str],
    attrs: &[(&'static str, Attr)],
) -> Spec {
    let mut inputs = vec![
        ("A", float(x)),
        ("W", float(&[4, 1, 3])),
        ("B", float(&[4])),
    ];
    let mut names = vec!["A", "W", "B"];
    if let Some(dims) = past {
        inputs.push(("P", float(dims)));
        names.push("P");
    }
    let convolution = node("com.microsoft.CausalConvWithState", &names, outputs, attrs);
    Spec::new(&inputs, vec![convolution]).microsoft()
}

/// `convolved` with a window of states of 2 samples, which onnxruntime's CPU
/// does not keep: the convolution by the last of them, and the samples before
/// each position.
fn windowed(x: &[i64], past: &[i64], outputs: &[&str], layout: &[(&'static str, Attr)]) -> Spec {
    let held = past[0];
    let axis = if layout.is_empty() { 2 } else { 1 };
    let mut inits = vec![("N".to_string(), int64(&[], &[held - 1]))];
    let mut nodes = vec![node("Gather", &["P", "N"], &["Q"], &[])];
    if outputs[0] == "Y" {
        let names = ["A", "W", "B", "Q"];
        nodes.push(node(
            "com.microsoft.CausalConvWithState",
            &names,
            outputs,
            layout,
        ));
    } else {
        nodes.push(node(
            "Concat",
            &["Q", "A"],
            &["J"],
            &[("axis", i(axis as i64))],
        ));
        inits.push(("X".into(), int64(&[1], &[axis as i64])));
        inits.push(("U".into(), int64(&[1], &[0])));
        let mut slots = Vec::new();
        for slot in 0..held {
            let [from, to, slice, whole] = ["F", "T", "S", "K"].map(|n| format!("{n}{slot}"));
            let start = x[axis] - (held - 1 - slot);
            if start > 0 {
                inits.push((from.clone(), int64(&[1], &[start])));
                inits.push((to.clone(), int64(&[1], &[start + 2])));
                nodes.push(node("Slice", &["J", &from, &to, "X"], &[&slice], &[]));
            } else {
                let zeros = vec![0.0; count(&past[1..])];
                inits.push((slice.clone(), floats(&past[1..], &zeros)));
            }
            nodes.push(node("Unsqueeze", &[&slice, "U"], &[&whole], &[]));
            slots.push(whole);
        }
        let slots: Vec<&str> = slots.iter().map(String::as_str).collect();
        nodes.push(node("Concat", &slots, &["Y"], &[("axis", i(0))]));
    }
    let attrs = [layout, &[("state_window", i(held))]].concat();
    let mut spec = convolved(x, Some(past), outputs, &attrs);
    spec.oracle = Some(Oracle {
        inits: Some(inits),
        nodes: Some(nodes),
        ..Oracle::default()
    });
    spec
}

/// `windowed`'s states after the first 2 of 5 positions, where the run says how
/// many there are.
fn windowed_as_given(past: &[i64]) -> Spec {
    let mut spec = windowed(&[2, 4, 2], past, &["Z", "Y"], &[]);
    let first = node("Slice", &["ALL", "ZERO", "HELD", "TWO"], &["A"], &[]);
    let bounds = named(&[("ZERO", int64(&[1], &[0])), ("TWO", int64(&[1], &[2]))]);
    spec.inputs[0] = ("ALL".to_string(), float(&[2, 4, 5]));
    spec.inputs.push(("HELD".to_string(), int64(&[1], &[2])));
    spec.nodes.insert(0, first.clone());
    spec.inits.extend(bounds.clone());
    let Some(Oracle {
        inits: Some(inits),
        nodes: Some(nodes),
        ..
    }) = &mut spec.oracle
    else {
        panic!("a windowed case runs its definition");
    };
    inits.extend(bounds);
    nodes.insert(0, first);
    spec.counted()
}

/// `convolved` of channels 1 to 4 of the 6 an input holds last, with a state of
/// 3 samples that keeps its own second, and the first `capacity` of its rows as
/// the third output. The case checks the output `checked`.
fn sliced(capacity: i64, checked: usize) -> Spec {
    let last = ("channels_last", i(1));
    let attrs = [
        last.clone(),
        ("input_channel_offset", i(1)),
        ("input_channels", i(4)),
        ("state_channels_last", i(0)),
        ("state_length", i(3)),
        ("state_update_capacity", i(capacity)),
    ];
    let outputs = [["Y", "S", "U"], ["Z", "Y", "U"], ["Z", "S", "Y"]][checked];
    let mut spec = convolved(&[2, 5, 6], Some(&[2, 4, 3]), &outputs, &attrs);
    let rows = node("Slice", &["A", "ONE", "FIVE", "TWO"], &["R"], &[]);
    let turned = [("perm", ints(&[0, 2, 1]))];
    let nodes = match checked {
        // The state is a sample longer than the convolution reads.
        0 => vec![
            rows,
            node("Slice", &["P", "ONE", "THREE", "TWO"], &["READ"], &[]),
            node("Transpose", &["READ"], &["Q"], &turned),
            node(
                "com.microsoft.CausalConvWithState",
                &["R", "W", "B", "Q"],
                &["Y", "S"],
                &[last],
            ),
        ],
        1 => vec![
            rows,
            node("Transpose", &["R"], &["RT"], &turned),
            node("Slice", &["RT", "TWO", "FIVE", "TWO"], &["Y"], &[]),
        ],
        _ => vec![
            rows,
            node("Concat", &["R", "BLANK"], &["J"], &[("axis", i(1))]),
            node("Slice", &["J", "ZERO", "MOST", "ONE"], &["Y"], &[]),
        ],
    };
    let blank = floats(&[2, 8, 4], &[0.0; 64]);
    let at = |v: i64| int64(&[1], &[v]);
    spec = spec.by(
        &[
            ("ZERO", at(0)),
            ("ONE", at(1)),
            ("TWO", at(2)),
            ("THREE", at(3)),
            ("FIVE", at(5)),
            ("MOST", at(capacity)),
            ("BLANK", blank),
        ],
        nodes,
    );
    spec
}

/// `convolved` whose input keeps its channels second and its states keep theirs
/// last.
fn turned_states(outputs: &[&str; 2]) -> Spec {
    let attrs = [("state_channels_last", i(1))];
    let turned = [("perm", ints(&[0, 2, 1]))];
    let nodes = vec![
        node("Transpose", &["P"], &["Q"], &turned),
        node(
            "com.microsoft.CausalConvWithState",
            &["A", "W", "B", "Q"],
            &[outputs[0], "SECOND"],
            &[],
        ),
        node("Transpose", &["SECOND"], &[outputs[1]], &turned),
    ];
    convolved(&[2, 4, 5], Some(&[2, 2, 4]), outputs, &attrs).by(&[], nodes)
}

fn contrib_causal(add: &mut impl FnMut(&str, Spec)) {
    let last = ("channels_last", i(1));
    let twice = ("dilation", i(2));
    let [output, state] = [["Y", "S"], ["Z", "Y"]];
    let first: &[i64] = &[2, 4, 5];
    add(
        "ContribCausalConv",
        convolved(first, None, &output, &[("activation", s("silu"))]),
    );
    add(
        "ContribCausalConvPast",
        convolved(
            first,
            Some(&[2, 4, 4]),
            &output,
            std::slice::from_ref(&twice),
        ),
    );
    let rows: &[i64] = &[2, 5, 2, 2];
    for (name, outputs) in [("", &output), ("State", &state)] {
        add(
            &format!("ContribCausalConvLast{name}"),
            convolved(
                rows,
                Some(&[2, 2, 2, 2]),
                outputs,
                std::slice::from_ref(&last),
            ),
        );
    }
    let slots: &[i64] = &[3, 2, 4, 2];
    add(
        "ContribCausalConvWindow",
        windowed(first, slots, &output, &[]),
    );
    add(
        "ContribCausalConvWindowStates",
        windowed(first, slots, &state, &[]),
    );
    // Fewer positions than states.
    add(
        "ContribCausalConvWindowShort",
        windowed(&[2, 4, 2], slots, &state, &[]),
    );
    add(
        "ContribCausalConvWindowOne",
        windowed(&[2, 4, 1], slots, &state, &[]),
    );
    add(
        "ContribCausalConvWindowLast",
        windowed(rows, &[2, 2, 2, 2, 2], &state, &[last]),
    );
    add("ContribCausalConvWindowGiven", windowed_as_given(slots));
    for (name, capacity, checked) in [
        ("", 3, 0),
        ("State", 3, 1),
        ("Update", 3, 2),
        // More rows than positions.
        ("UpdateShort", 7, 2),
    ] {
        add(
            &format!("ContribCausalConvSliced{name}"),
            sliced(capacity, checked),
        );
    }
    add("ContribCausalConvStateTurned", turned_states(&output));
    add("ContribCausalConvStateTurnedState", turned_states(&state));
}

/// `MaxPool`'s second output. The input repeats each element, so windows hold
/// ties.
fn pooled_indices(add: &mut impl FnMut(&str, Spec)) {
    let run = |dims: &[i64], attrs: &[(&str, Attr)]| {
        let count: i64 = dims.iter().product();
        let values: Vec<f64> = (0..count)
            .map(|k| ((k * 7 + k / 5) % 11) as f64 - 5.0)
            .collect();
        let nodes = vec![node("MaxPool", &["A"], &["R", "Y"], attrs)];
        Spec::new(&[("A", floats(dims, &values))], nodes)
            .out(INT64)
            .opset(12)
    };
    let [two, three] = [2, 3].map(|k| ("kernel_shape", ints(&[k, k])));
    let by_two = ("strides", ints(&[2, 2]));
    let images = [2, 3, 5, 4];
    add(
        "MaxPoolIndices",
        run(&images, &[two.clone(), by_two.clone()]),
    );
    let around = ("pads", ints(&[1, 0, 1, 1]));
    let apart = ("dilations", ints(&[2, 1]));
    add(
        "MaxPoolIndicesDilated",
        run(&images, &[two.clone(), around.clone(), apart]),
    );
    add(
        "MaxPoolIndicesByColumns",
        run(&images, &[three.clone(), around, ("storage_order", i(1))]),
    );
    for (name, mode) in [("Upper", "SAME_UPPER"), ("Lower", "SAME_LOWER")] {
        add(
            &format!("MaxPoolIndicesSame{name}"),
            run(
                &images,
                &[two.clone(), by_two.clone(), ("auto_pad", s(mode))],
            ),
        );
    }
    let ceil = ("ceil_mode", i(1));
    add("MaxPoolIndicesCeil", run(&images, &[three, by_two, ceil]));
    add(
        "MaxPoolIndicesOfRow",
        run(&[2, 2, 9], &[("kernel_shape", ints(&[3]))]),
    );
    for (name, order) in [("", 0), ("ByColumns", 1)] {
        let attrs = [
            ("kernel_shape", ints(&[2, 1, 2])),
            ("storage_order", i(order)),
        ];
        add(
            &format!("MaxPoolIndicesOfVolume{name}"),
            run(&[1, 2, 3, 2, 4], &attrs),
        );
    }
}

/// `op` over an input of `dims`.
fn pool(op: &str, dims: &[i64], attrs: &[(&str, Attr)]) -> Spec {
    Spec::new(&[("A", float(dims))], one(op, &["A"], attrs))
}

fn pools(add: &mut impl FnMut(&str, Spec)) {
    let [two, three] = [&[2, 2], &[3, 3]].map(|k: &[i64; 2]| ("kernel_shape", ints(k)));
    let by_two = ("strides", ints(&[2, 2]));
    let ceil = ("ceil_mode", i(1));
    let around = ("pads", ints(&[1, 1, 1, 1]));
    for op in ["MaxPool", "AveragePool", "LpPool"] {
        // The version that gives `LpPool` its `ceil_mode` and `dilations`.
        let pool = |dims: &[i64], attrs: &[(&str, Attr)]| pool(op, dims, attrs).opset(19);
        add(op, pool(&[1, 2, 4, 4], &[two.clone(), by_two.clone()]));
        add(
            &format!("{op}Padded"),
            pool(&[1, 2, 4, 4], &[three.clone(), around.clone()]),
        );
        add(
            &format!("{op}Ceil"),
            pool(&[1, 2, 5, 5], &[two.clone(), by_two.clone(), ceil.clone()]),
        );
        add(
            &format!("{op}ValidCeil"),
            pool(
                &[1, 2, 5, 5],
                &[
                    two.clone(),
                    by_two.clone(),
                    ceil.clone(),
                    ("auto_pad", s("VALID")),
                ],
            )
            .exact(valid_pool_exact),
        );
        add(
            &format!("{op}SameUpper"),
            pool(
                &[1, 2, 5, 5],
                &[three.clone(), by_two.clone(), ("auto_pad", s("SAME_UPPER"))],
            ),
        );
        add(
            &format!("{op}SameLower"),
            pool(&[1, 2, 4, 4], &[two.clone(), ("auto_pad", s("SAME_LOWER"))]),
        );
        add(
            &format!("{op}Dilated"),
            pool(&[1, 2, 5, 5], &[two.clone(), ("dilations", ints(&[2, 2]))]),
        );
        add(
            &format!("{op}1D"),
            pool(
                &[1, 2, 7],
                &[("kernel_shape", ints(&[3])), ("strides", ints(&[2]))],
            ),
        );
    }
    let counted = ("count_include_pad", i(1));
    let average = |dims: &[i64], attrs: &[(&str, Attr)]| pool("AveragePool", dims, attrs);
    add(
        "AveragePoolCounted",
        average(
            &[1, 2, 4, 4],
            &[three.clone(), around.clone(), counted.clone()],
        ),
    );
    add(
        "AveragePoolCountedCeil",
        average(
            &[1, 1, 4, 5],
            &[
                three.clone(),
                by_two.clone(),
                around.clone(),
                ceil.clone(),
                counted.clone(),
            ],
        )
        .opset(19),
    );
    // A third window along each axis would start in the trailing pad.
    add(
        "AveragePoolCountedDropped",
        average(
            &[1, 1, 3, 3],
            &[two.clone(), by_two, around.clone(), ceil, counted],
        )
        .opset(19),
    );
    add(
        "AveragePoolHalf",
        over_halves(average(&[1, 2, 4, 4], &[three, around]), &["A"]),
    );
    for (name, p) in [("LpPoolOne", 1), ("LpPoolThree", 3)] {
        add(
            name,
            pool("LpPool", &[1, 2, 4, 4], &[two.clone(), ("p", i(p))]),
        );
    }
}

fn deformed(add: &mut impl FnMut(&str, Spec)) {
    let deformed = |shapes: &[(&'static str, &[i64])], inputs: &[&str], attrs: &[(&str, Attr)]| {
        let given: Vec<_> = shapes.iter().map(|(n, dims)| (*n, float(dims))).collect();
        Spec::new(&given, one("DeformConv", inputs, attrs)).opset(19)
    };
    add(
        "DeformConv",
        deformed(
            &[
                ("A", &[1, 1, 4, 4]),
                ("W", &[1, 1, 2, 2]),
                ("O", &[1, 8, 3, 3]),
            ],
            &["A", "W", "O"],
            &[],
        ),
    );
    add(
        "DeformConvMask",
        deformed(
            &[
                ("A", &[2, 2, 4, 4]),
                ("W", &[3, 2, 2, 2]),
                ("O", &[2, 8, 3, 3]),
                ("B", &[3]),
                ("M", &[2, 4, 3, 3]),
            ],
            &["A", "W", "O", "B", "M"],
            &[],
        ),
    );
    add(
        "DeformConvGrouped",
        deformed(
            &[
                ("A", &[1, 4, 5, 6]),
                ("W", &[6, 2, 3, 2]),
                ("O", &[1, 48, 3, 3]),
            ],
            &["A", "W", "O"],
            &[
                ("group", i(2)),
                ("offset_group", i(4)),
                ("strides", ints(&[2, 1])),
                ("dilations", ints(&[1, 3])),
                ("pads", ints(&[1, 0, 1, 0])),
            ],
        ),
    );
}

fn transposed(add: &mut impl FnMut(&str, Spec)) {
    let transposed = |a: &[i64], w: &[i64], attrs: &[(&str, Attr)]| {
        Spec::new(
            &[("A", float(a)), ("W", float(w))],
            one("ConvTranspose", &["A", "W"], attrs),
        )
    };
    let by_two = ("strides", ints(&[2, 2]));
    add(
        "ConvTranspose",
        Spec::new(
            &[
                ("A", float(&[1, 2, 3, 3])),
                ("W", float(&[2, 3, 3, 3])),
                ("B", float(&[3])),
            ],
            one("ConvTranspose", &["A", "W", "B"], &[]),
        ),
    );
    // Padded past the kernel's reach, so that the input itself is cropped.
    add(
        "ConvTransposePads",
        transposed(
            &[1, 1, 3, 4],
            &[1, 2, 2, 3],
            &[by_two.clone(), ("pads", ints(&[2, 1, 0, 1]))],
        ),
    );
    add(
        "ConvTransposeGrouped",
        transposed(&[2, 4, 2, 2], &[4, 1, 2, 2], &[("group", i(2))]),
    );
    add(
        "ConvTransposeDilated",
        transposed(
            &[1, 1, 3, 3],
            &[1, 1, 2, 2],
            &[
                by_two.clone(),
                ("dilations", ints(&[2, 3])),
                ("output_padding", ints(&[1, 0])),
            ],
        ),
    );
    add(
        "ConvTransposeOutputShape",
        transposed(
            &[1, 1, 3, 3],
            &[1, 1, 3, 3],
            &[by_two.clone(), ("output_shape", ints(&[6, 5]))],
        ),
    );
    add(
        "ConvTransposeOutputShapeBefore11",
        transposed(
            &[1, 1, 3, 3],
            &[1, 1, 3, 3],
            &[by_two.clone(), ("output_shape", ints(&[6, 5]))],
        )
        .opset(9)
        .exact(shaped_exact),
    );
    for mode in ["SAME_UPPER", "SAME_LOWER", "VALID"] {
        add(
            &format!(
                "ConvTranspose{}",
                match mode {
                    "SAME_UPPER" => "SameUpper",
                    "SAME_LOWER" => "SameLower",
                    _ => "Valid",
                }
            ),
            transposed(
                &[1, 1, 3, 3],
                &[1, 1, 3, 3],
                &[by_two.clone(), ("auto_pad", s(mode))],
            ),
        );
    }
    add(
        "ConvTranspose1D",
        transposed(&[1, 1, 4], &[1, 1, 3], &[("strides", ints(&[3]))]),
    );
    add(
        "ConvTransposeHalf",
        over_halves(
            transposed(&[1, 2, 3, 3], &[2, 1, 3, 3], &[by_two]),
            &["A", "W"],
        ),
    );
}

fn images(add: &mut impl FnMut(&str, Spec)) {
    let image = |a: &[i64], shape: &[i64], block: &[i64], attrs: &[(&str, Attr)]| {
        let count = [shape.len() as i64];
        Spec::new(&[("A", float(a))], one("Col2Im", &["A", "S", "K"], attrs))
            .inits(&[("S", int64(&count, shape)), ("K", int64(&count, block))])
            .opset(18)
    };
    add("Col2Im", image(&[2, 10, 5], &[5, 5], &[1, 5], &[]));
    add(
        "Col2ImOverlapping",
        image(
            &[1, 8, 4],
            &[4, 5],
            &[2, 2],
            &[
                ("pads", ints(&[0, 1, 1, 0])),
                ("strides", ints(&[2, 2])),
                ("dilations", ints(&[1, 2])),
            ],
        ),
    );
    add(
        "Col2Im3D",
        image(
            &[1, 4, 8],
            &[2, 3, 4],
            &[1, 2, 2],
            &[("strides", ints(&[1, 1, 2]))],
        ),
    );

    let unpooled = |indices: [i64; 4], operands: &[&str]| {
        Spec::new(
            &[
                ("A", floats(&[1, 1, 2, 2], &[1.0, 2.0, 3.0, 4.0])),
                ("I", int64(&[1, 1, 2, 2], &indices)),
            ],
            one(
                "MaxUnpool",
                operands,
                &[("kernel_shape", ints(&[2, 2])), ("strides", ints(&[2, 2]))],
            ),
        )
    };
    add("MaxUnpool", unpooled([5, 7, 13, 15], &["A", "I"]));
    let shape = [("S", int64(&[4], &[1, 1, 5, 5]))];
    let shaped = unpooled([6, 8, 16, 18], &["A", "I", "S"]).exact(unpool_exact);
    add("MaxUnpoolOutputShape", shaped.clone().inits(&shape));
    // Which the run is given.
    let mut fed = shaped.counted();
    fed.inputs.extend(named(&shape));
    add("MaxUnpoolFed", fed);
}

/// `CausalConvWithState`, which onnxruntime does not run: the convolution of
/// the past joined to the input, 2 channels each by its own kernel.
fn causal(add: &mut impl FnMut(&str, Spec)) {
    // `sizes`: the input's length, the kernel's and the dilation.
    let causal = |sizes: [i64; 3], past: bool, silu: bool, state: bool| {
        let [length, kernel, dilation] = sizes;
        let history = [2, 2, (kernel - 1) * dilation];
        let mut inputs = vec![
            ("A", float(&[2, 2, length])),
            ("W", float(&[2, 1, kernel])),
            ("B", float(&[2])),
        ];
        let mut inits = vec![
            ("F", int64(&[1], &[length])),
            ("L", int64(&[1], &[length + history[2]])),
            ("X", int64(&[1], &[2])),
        ];
        if past {
            inputs.push(("P", float(&history)));
        } else {
            let count =
                usize::try_from(history.iter().product::<i64>()).expect("a size is positive");
            inits.push(("P", floats(&history, &vec![0.0; count])));
        }
        let joined = node("Concat", &["P", "A"], &["J"], &[("axis", i(2))]);
        let nodes = if state {
            vec![joined, node("Slice", &["J", "F", "L", "X"], &["Y"], &[])]
        } else {
            let spaced = [("group", i(2)), ("dilations", ints(&[dilation]))];
            let convolved = |y: &str| node("Conv", &["J", "W", "B"], &[y], &spaced);
            if silu {
                vec![
                    joined,
                    convolved("Z"),
                    node("Sigmoid", &["Z"], &["G"], &[]),
                    node("Mul", &["Z", "G"], &["Y"], &[]),
                ]
            } else {
                vec![joined, convolved("Y")]
            }
        };
        let activation = s(if silu { "silu" } else { "none" });
        // Version 27 has no `dilation`.
        let mut attrs = vec![("activation", activation)];
        if dilation != 1 {
            attrs.push(("dilation", i(dilation)));
        }
        let mut spec = Spec::new(
            &inputs,
            vec![node(
                "CausalConvWithState",
                &["A", "W", "B", if past { "P" } else { "" }],
                if state { &["Z", "Y"] } else { &["Y", "S"] },
                &attrs,
            )],
        )
        .opset(if dilation == 1 { 27 } else { 29 });
        spec.oracle = Some(Oracle {
            inits: Some(named(&inits)),
            nodes: Some(nodes),
            opset: Some(13),
            ..Oracle::default()
        });
        spec
    };
    add(
        "CausalConvWithState",
        causal([6, 3, 1], false, false, false),
    );
    add(
        "CausalConvWithStateSilu",
        causal([5, 3, 2], true, true, false),
    );
    add(
        "CausalConvWithStateNext",
        causal([6, 3, 1], true, false, true),
    );
    // Fewer samples than the state holds.
    add(
        "CausalConvWithStateShort",
        causal([2, 3, 2], false, false, true),
    );
    add(
        "CausalConvWithStateEmpty",
        causal([4, 1, 1], false, false, true),
    );
}

/// `ConvStateReplay` of 2 batches of 3 channels, a history of 4 and 5 captured
/// samples, of which `kept` are retained, which onnxruntime computes on WebGPU
/// alone. `Y` is the destination with its view written over.
fn replayed(kept: i64, half: bool) -> Spec {
    let bytes = if half { 2 } else { 4 };
    let given = Spec::new(
        &[
            ("A", float(&[27])),
            ("B", float(&[31])),
            ("C", float(&[30])),
        ],
        one("com.microsoft.ConvStateReplay", &["A", "B", "C", "M"], &[]),
    )
    .inits(&[(
        "M",
        int64(&[8], &[2 * bytes, 5 * bytes, bytes, 2, 3, 4, 5, kept]),
    )])
    .microsoft();
    let part = |x: &str, from: &str, to: &str, y: &str| {
        let flat = format!("F{y}");
        [
            node("Slice", &[x, from, to], &[&flat], &[]),
            node("Reshape", &[&flat, &format!("D{y}")], &[y], &[]),
        ]
    };
    let mut nodes = [part("WA", "TWO", "SE", "SV"), part("WB", "ONE", "CE", "CV")].concat();
    nodes.extend([
        node("Transpose", &["CV"], &["CT"], &[("perm", ints(&[0, 2, 1]))]),
        node("Slice", &["CT", "ZERO", "KEPT", "TWO"], &["CK"], &[]),
        node("Concat", &["SV", "CK"], &["J"], &[("axis", i(2))]),
        node("Slice", &["J", "TAIL", "END", "TWO"], &["JT"], &[]),
        node("Reshape", &["JT", "FLAT"], &["V"], &[]),
        node("Slice", &["WC", "ZERO", "FIVE"], &["PRE"], &[]),
        node("Slice", &["WC", "AFTER", "END"], &["POST"], &[]),
        node("Concat", &["PRE", "V", "POST"], &["M"], &[("axis", i(0))]),
    ]);
    defined(
        given,
        half,
        &[
            ("ZERO", int64(&[1], &[0])),
            ("ONE", int64(&[1], &[1])),
            ("TWO", int64(&[1], &[2])),
            ("FIVE", int64(&[1], &[5])),
            ("SE", int64(&[1], &[26])),
            ("CE", int64(&[1], &[31])),
            ("AFTER", int64(&[1], &[29])),
            ("KEPT", int64(&[1], &[kept])),
            ("TAIL", int64(&[1], &[-4])),
            ("END", int64(&[1], &[i64::MAX])),
            ("FLAT", int64(&[1], &[-1])),
            ("DSV", int64(&[3], &[2, 3, 4])),
            ("DCV", int64(&[3], &[2, 5, 3])),
        ],
        &nodes,
    )
}

fn replays(add: &mut impl FnMut(&str, Spec)) {
    // More samples than the history holds, and none.
    for (name, kept, half) in [
        ("", 3, false),
        ("Past", 5, false),
        ("None", 0, false),
        ("Half", 3, true),
    ] {
        add(&format!("ConvStateReplay{name}"), replayed(kept, half));
    }
}
