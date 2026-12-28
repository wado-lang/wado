//! The cases of the attentions onnxruntime's transformer optimizer writes.

use loam_oracle::model::{Attr, FLOAT, FLOAT16, INT8, INT32, UINT8, node};

use super::contrib_quantization::small as small_bytes;
use super::quantization::{below_half, byte, over, scale};
use super::{
    Oracle, Spec, T, count, f, float, floats, halves, i, int64, integers, ints, named, one,
    over_halves, to,
};

/// What a masked score takes where a case shows how it is taken: of the size of
/// a score, so that adding it and writing it part.
const FILL: f64 = -1.5;

/// XLA fuses a product of halves into the sum that takes it, leaving it
/// unrounded, where it compiles for AVX-512, and rounds it where it compiles for
/// AVX2. A product by a wave of a `small` operand is at most a half, so fusing
/// moves the sum by at most 2^-12, and the half it rounds to by at most one step
/// below 1, 2^-11.
const FUSED: f32 = 5e-4;

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    projected(add);
    quantized(add);
    projected_one(add);
    given_apart(add);
    given_in_order(add);
    given_one(add);
    shared_buffers(add);
    searches(add);
    multimodal_rotations(add);
    gemma_rotations(add);
}

/// Floats of at most a half, whose scores a softmax takes without magnifying
/// how each was rounded.
pub(super) fn small(dims: &[i64]) -> T {
    let values: Vec<f64> = halves(count(dims)).iter().map(|v| v / 6.0).collect();
    floats(dims, &values)
}

/// `op` of 2 heads given the operands `operands` names, each of the shape
/// `shapes` gives it, whose output `Y` is the one `outputs` calls it.
fn attending(
    op: &str,
    shapes: &[(&str, &[i64])],
    operands: &[&str],
    outputs: &[&str],
    attrs: &[(&str, Attr)],
) -> Spec {
    let read: Vec<(&str, T)> = shapes
        .iter()
        .filter(|(n, _)| operands.contains(n))
        .map(|(n, dims)| (*n, small(dims)))
        .collect();
    let attrs = [attrs, &[("num_heads", i(2))]].concat();
    Spec::new(&read, vec![node(op, operands, outputs, &attrs)]).microsoft()
}

/// `Attention` of 2 batches and 3 tokens.
fn projecting(operands: &[&str], outputs: &[&str], attrs: &[(&str, Attr)]) -> Spec {
    let shapes: [(&str, &[i64]); 6] = [
        ("A", &[2, 3, 5]),
        ("W", &[5, 12]),
        ("B", &[12]),
        ("P", &[2, 2, 2, 2, 2]),
        ("BP", &[2, 2, 2, 6, 2]),
        ("E", &[1, 2, 3, 3]),
    ];
    attending("com.microsoft.Attention", &shapes, operands, outputs, attrs)
}

fn mask(dims: &[i64], values: &[i64]) -> [(&'static str, T); 1] {
    [("M", integers(INT32, dims, values))]
}

fn projected(add: &mut impl FnMut(&str, Spec)) {
    let plain = ["A", "W", "B"];
    let masked = ["A", "W", "B", "M"];
    let causal = ("unidirectional", i(1));
    let fill = ("mask_filter_value", f(FILL));
    add("ContribAttention", projecting(&plain, &["Y"], &[]));
    add(
        "ContribAttentionNoBias",
        // onnxruntime crashes where the optional bias is absent.
        Spec {
            oracle: Some(Oracle {
                inits: Some(named(&[("B", floats(&[12], &[0.0; 12]))])),
                nodes: Some(projecting(&plain, &["Y"], &[]).nodes),
                ..Oracle::default()
            }),
            ..projecting(&["A", "W"], &["Y"], &[])
        },
    );
    add(
        "ContribAttentionScale",
        projecting(&plain, &["Y"], &[("scale", f(0.25))]),
    );
    add(
        "ContribAttentionScaleZero",
        projecting(&plain, &["Y"], &[("scale", f(0.0))]),
    );
    add(
        "ContribAttentionSizes",
        attending(
            "com.microsoft.Attention",
            &[("A", &[2, 3, 5]), ("W", &[5, 14]), ("B", &[14])],
            &plain,
            &["Y"],
            &[("qkv_hidden_sizes", ints(&[4, 4, 6]))],
        ),
    );
    add(
        "ContribAttentionCausal",
        projecting(&plain, &["Y"], std::slice::from_ref(&causal)),
    );
    add(
        "ContribAttentionCausalFill",
        projecting(&plain, &["Y"], &[causal.clone(), fill.clone()]),
    );
    let mut held = |name: &str, mask: [(&str, T); 1], attrs: &[(&str, Attr)]| {
        add(
            &format!("ContribAttention{name}"),
            projecting(&masked, &["Y"], attrs).inits(&mask),
        );
    };
    let raw = || mask(&[2, 3], &[1, 0, 1, 0, 1, 1]);
    held("Mask", raw(), &[]);
    held("MaskFill", raw(), std::slice::from_ref(&fill));
    held("MaskCausalFill", raw(), &[causal.clone(), fill.clone()]);
    held("MaskNone", mask(&[2, 3], &[0, 0, 0, 1, 1, 0]), &[]);
    held(
        "MaskEach",
        mask(
            &[2, 3, 3],
            &[1, 0, 1, 0, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 1, 1, 0, 0],
        ),
        &[],
    );
    held("Ends", mask(&[2], &[2, 3]), &[]);
    held("Range", mask(&[4], &[3, 2, 1, 0]), &[]);
    held("RangeFill", mask(&[4], &[3, 2, 1, 0]), &[fill]);
    held("PackedEnds", mask(&[8], &[3, 2, 0, 1, 2, 0, 3, 1]), &[]);
    add(
        "ContribAttentionAdded",
        projecting(&["A", "W", "B", "", "", "E"], &["Y"], &[]),
    );
    let past = ["A", "W", "B", "", "P"];
    add(
        "ContribAttentionPast",
        projecting(&past, &["Y", "R"], std::slice::from_ref(&causal)),
    );
    // onnxruntime's CPU takes no mask of every position by every other, so it
    // takes the rows and the columns the 3 queries after 2 positions read.
    let kept = |row: i64, column: i64| i64::from((row * 5 + column * 3) % 4 != 1);
    let of = |rows: std::ops::Range<i64>, columns: i64| -> Vec<i64> {
        (0..2)
            .flat_map(|b| rows.clone().map(move |r| r + b))
            .flat_map(|r| (0..columns).map(move |c| kept(r, c)))
            .collect()
    };
    let mut every = projecting(&["A", "W", "B", "M", "P"], &["Y", "R"], &[])
        .inits(&mask(&[2, 1, 6, 6], &of(0..6, 6)));
    every.oracle = Some(Oracle {
        inits: Some(named(&mask(&[2, 3, 5], &of(2..5, 5)))),
        ..Oracle::default()
    });
    add("ContribAttentionMaskEvery", every);
    add(
        "ContribAttentionPresent",
        projecting(&past, &["R", "Y"], &[]),
    );
    add(
        "ContribAttentionPastMask",
        projecting(&["A", "W", "B", "M", "P"], &["Y", "R"], &[causal])
            .inits(&mask(&[2, 5], &[0, 1, 1, 1, 1, 1, 1, 1, 1, 0])),
    );
}

/// `QAttention` of 2 heads, 2 batches and 3 tokens.
fn quantized(add: &mut impl FnMut(&str, Spec)) {
    let of = |rest: &[(&str, T)], scale_of_weight: T, attrs: &[(&str, Attr)]| {
        let first = [
            ("B", small_bytes(&[4, 12])),
            ("D", small(&[12])),
            ("SA", scale(0.0066)),
            ("SB", scale_of_weight),
        ];
        over(
            "com.microsoft.QAttention",
            &[("A", below_half(&[2, 3, 4]))],
            &[&first, rest].concat(),
            &[attrs, &[("num_heads", i(2))]].concat(),
            FLOAT,
        )
        .microsoft()
    };
    add("QAttention", of(&[], scale(0.0051), &[]));
    let zeros: Vec<i64> = (0..12).map(|k| k * 5 % 9 - 4).collect();
    let scales: Vec<f64> = (0..12).map(|k| f64::from(k % 5 + 2) / 1000.0).collect();
    let [ends] = mask(&[2], &[2, 3]);
    add(
        "QAttentionColumns",
        of(
            &[
                ends,
                ("ZA", byte(UINT8, 53)),
                ("ZB", integers(INT8, &[12], &zeros)),
            ],
            floats(&[12], &scales),
            &[("unidirectional", i(1))],
        ),
    );
    let mut past = of(
        &[
            ("", scale(0.0)),
            ("ZA", byte(UINT8, 53)),
            ("ZB", byte(INT8, 5)),
            ("P", small(&[2, 2, 2, 2, 2])),
        ],
        scale(0.0051),
        &[],
    );
    // onnxruntime gives the present state wherever it is given the past one.
    for (name, outputs) in [("Past", ["R", "O"]), ("Present", ["O", "R"])] {
        past.nodes[1].outputs = outputs.map(String::from).to_vec();
        add(&format!("QAttention{name}"), past.clone());
    }
}

/// `DecoderMaskedSelfAttention` of 2 batches, which onnxruntime computes on CUDA
/// alone, as `Attention` does of one token.
fn projected_one(add: &mut impl FnMut(&str, Spec)) {
    let of = |operands: &[&str], outputs: &[&str], attrs: &[(&str, Attr)]| {
        let shapes: [(&str, &[i64]); 4] = [
            ("A", &[2, 1, 5]),
            ("W", &[5, 12]),
            ("B", &[12]),
            ("P", &[2, 2, 2, 3, 2]),
        ];
        let on_cpu = attending("com.microsoft.Attention", &shapes, operands, outputs, attrs);
        let operands = [operands, &["L"]].concat();
        let [mask] = mask(&[2, 4], &[1, 0, 1, 1, 0, 1, 1, 1]);
        Spec {
            oracle: Some(Oracle {
                nodes: Some(on_cpu.nodes),
                ..Oracle::default()
            }),
            ..attending(
                "com.microsoft.DecoderMaskedSelfAttention",
                &shapes,
                &operands,
                outputs,
                attrs,
            )
        }
        .inits(&[mask, ("L", integers(INT32, &[1], &[3]))])
    };
    let plain = ["A", "W", "B", "", "P", ""];
    add("DecoderSelf", of(&plain, &["Y", "R"], &[]));
    add("DecoderSelfPresent", of(&plain, &["R", "Y"], &[]));
    add(
        "DecoderSelfMasked",
        of(
            &["A", "W", "B", "M", "P", ""],
            &["Y", "R"],
            &[("mask_filter_value", f(FILL)), ("scale", f(0.25))],
        ),
    );
}

/// `DecoderMaskedMultiHeadAttention` of 2 batches, which onnxruntime's CPU
/// computes only in a shared buffer, as `MultiHeadAttention` does of one query.
fn given_one(add: &mut impl FnMut(&str, Spec)) {
    let of = |operands: &[&str], outputs: &[&str], attrs: &[(&str, Attr)]| {
        let shapes: [(&str, &[i64]); 10] = [
            ("A", &[2, 1, 4]),
            ("K", &[2, 1, 4]),
            ("V", &[2, 1, 4]),
            ("E", &[2, 1, 1, 4]),
            ("PK", &[2, 2, 3, 2]),
            ("PV", &[2, 2, 3, 2]),
            ("B", &[12]),
            ("KH", &[2, 2, 5, 2]),
            ("VH", &[2, 2, 5, 2]),
            ("QKV", &[2, 1, 12]),
        ];
        let op = "com.microsoft.DecoderMaskedMultiHeadAttention";
        let mut spec = attending(op, &shapes, operands, outputs, attrs);
        let held = |at: usize| operands.get(at).copied().unwrap_or("");
        let packed = held(1).is_empty();
        let [q, k, v] = if packed {
            ["A", "K", "V"]
        } else {
            [held(0), held(1), held(2)]
        };
        let mut nodes = Vec::new();
        if packed {
            nodes.push(node(
                "Split",
                &[held(0)],
                &["A", "K", "V"],
                &[("axis", i(2))],
            ));
        }
        nodes.push(node(
            "com.microsoft.MultiHeadAttention",
            &[q, k, v, held(10), held(3), held(4), held(5), held(6)],
            outputs,
            &[attrs, &[("num_heads", i(2))]].concat(),
        ));
        spec.oracle = Some(Oracle {
            nodes: Some(nodes),
            ..Oracle::default()
        });
        spec
    };
    let past = ["A", "K", "V", "", "", "PK", "PV"];
    let outputs = ["Y", "RK", "RV"];
    add("DecoderMultiHead", of(&past, &outputs, &[]));
    add(
        "DecoderMultiHeadPresent",
        of(&past, &["R", "RK", "Y"], &[("scale", f(0.25))]),
    );
    let whole = ["A", "K", "V", "M", "E", "PK", "PV", "", "", "", "B"];
    add(
        "DecoderMultiHeadMasked",
        of(&whole, &outputs, &[("mask_filter_value", f(FILL))])
            .inits(&mask(&[2, 4], &[1, 0, 1, 1, 0, 1, 1, 1])),
    );
    let mut scores = of(&past, &["R", "RK", "RV", "Y"], &[]);
    scores.nodes[0].attrs.push(("output_qk".into(), i(1)));
    add("DecoderMultiHeadScores", scores);
    add("DecoderMultiHeadCross", of(&["A", "KH", "VH"], &["Y"], &[]));
    add(
        "DecoderMultiHeadPacked",
        of(&["QKV", "", "", "", "", "PK", "PV"], &outputs, &[]),
    );
}

/// `MultiHeadAttention` of 2 batches, 3 queries over 5 keys.
fn apart(operands: &[&str], outputs: &[&str], attrs: &[(&str, Attr)]) -> Spec {
    let shapes: [(&str, &[i64]); 14] = [
        ("A", &[2, 3, 4]),
        ("K", &[2, 5, 4]),
        ("V", &[2, 5, 6]),
        ("B", &[14]),
        ("BH", &[12]),
        ("E", &[2, 1, 3, 5]),
        ("KV", &[2, 5, 2, 2, 2]),
        ("KH", &[2, 2, 5, 2]),
        ("VH", &[2, 2, 5, 2]),
        ("PK", &[2, 2, 2, 2]),
        ("PV", &[2, 2, 2, 2]),
        ("BK", &[2, 2, 6, 2]),
        ("BV", &[2, 2, 6, 2]),
        ("QKV", &[2, 3, 2, 3, 2]),
    ];
    attending(
        "com.microsoft.MultiHeadAttention",
        &shapes,
        operands,
        outputs,
        attrs,
    )
}

fn given_apart(add: &mut impl FnMut(&str, Spec)) {
    let plain = ["A", "K", "V"];
    let masked = ["A", "K", "V", "", "M"];
    add("MultiHeadAttention", apart(&plain, &["Y"], &[]));
    add(
        "MultiHeadAttentionBias",
        apart(&["A", "K", "V", "B"], &["Y"], &[]),
    );
    add(
        "MultiHeadAttentionScale",
        apart(&plain, &["Y"], &[("scale", f(0.25))]),
    );
    // onnxruntime reads a scale of 0 as none.
    add(
        "MultiHeadAttentionScaleZero",
        apart(&plain, &["Y"], &[("scale", f(0.0))]),
    );
    // onnxruntime's CPU takes neither packed form, but the parts either holds.
    let unpacked = |spec: Spec, length: i64, parts: &[&str]| {
        let packed = spec.nodes[0].inputs.last().expect("a packed operand");
        let split: Vec<String> = parts.iter().map(|p| format!("{p}S")).collect();
        let split: Vec<&str> = split.iter().map(String::as_str).collect();
        let mut nodes = vec![node("Split", &[packed, "N"], &split, &[("axis", i(3))])];
        nodes
            .extend((parts.iter().zip(&split)).map(|(p, s)| node("Reshape", &[s, "D"], &[p], &[])));
        nodes.extend(apart(&plain, &["Y"], &[]).nodes);
        let ones = vec![1; parts.len()];
        Spec {
            oracle: Some(Oracle {
                inits: Some(named(&[
                    ("N", int64(&[parts.len() as i64], &ones)),
                    ("D", int64(&[3], &[2, length, 4])),
                ])),
                nodes: Some(nodes),
                ..Oracle::default()
            }),
            ..spec
        }
    };
    add(
        "MultiHeadAttentionPacked",
        unpacked(apart(&["QKV"], &["Y"], &[]), 3, &plain),
    );
    add(
        "MultiHeadAttentionPackedKeys",
        unpacked(apart(&["A", "KV"], &["Y"], &[]), 5, &["K", "V"]),
    );
    add(
        "MultiHeadAttentionByHead",
        apart(&["A", "KH", "VH"], &["Y"], &[]),
    );
    add(
        "MultiHeadAttentionByHeadBias",
        apart(&["A", "KH", "VH", "BH"], &["Y"], &[]),
    );
    add(
        "MultiHeadAttentionEnds",
        apart(&masked, &["Y"], &[]).inits(&mask(&[2], &[4, 2])),
    );
    add(
        "MultiHeadAttentionMask",
        apart(&masked, &["Y"], &[]).inits(&mask(&[2, 5], &[1, 0, 1, 1, 0, 0, 1, 1, 0, 1])),
    );
    let each: Vec<i64> = (0..30).map(|at| i64::from(at % 4 != 1)).collect();
    add(
        "MultiHeadAttentionMaskEach",
        apart(&masked, &["Y"], &[]).inits(&mask(&[2, 3, 5], &each)),
    );
    add(
        "MultiHeadAttentionAdded",
        apart(&["A", "K", "V", "", "", "E"], &["Y"], &[]),
    );
    add(
        "MultiHeadAttentionScores",
        apart(
            &masked,
            &["R", "", "", "Y"],
            &[("mask_filter_value", f(FILL))],
        )
        .inits(&mask(&[2, 5], &[1, 0, 1, 1, 0, 0, 1, 1, 0, 1])),
    );
}

/// `MultiHeadAttention` whose tokens attend only the ones before them.
fn given_in_order(add: &mut impl FnMut(&str, Spec)) {
    let causal = [("unidirectional", i(1))];
    add(
        "MultiHeadAttentionCausal",
        apart(&["A", "A", "A"], &["Y"], &causal),
    );
    // Of more keys than queries, onnxruntime lets the last query attend them
    // all, against "every token can only attend to previous tokens". So it
    // takes the order as a mask.
    let earlier: Vec<i64> = (0..30).map(|at| i64::from(at % 5 <= at / 5 % 3)).collect();
    add(
        "MultiHeadAttentionCausalKeys",
        Spec {
            oracle: Some(Oracle {
                inits: Some(named(&mask(&[2, 3, 5], &earlier))),
                nodes: Some(apart(&["A", "K", "V", "", "M"], &["Y"], &[]).nodes),
                ..Oracle::default()
            }),
            ..apart(&["A", "K", "V"], &["Y"], &causal)
        },
    );
    let past = ["A", "A", "A", "", "", "", "PK", "PV"];
    for (name, outputs) in [
        ("Past", ["Y", "RK", "RV"]),
        ("PresentKey", ["R", "Y", "RV"]),
        ("PresentValue", ["R", "RK", "Y"]),
    ] {
        add(
            &format!("MultiHeadAttention{name}"),
            apart(&past, &outputs, &causal),
        );
    }
}

/// How many of the 6 positions of the buffers of `shared_buffers` and
/// `searches` are past.
fn past_length() -> (&'static str, T) {
    ("N", integers(INT32, &[1], &[2]))
}

/// Attentions whose past and present are one buffer. onnxruntime computes one
/// only where it gives both presents.
fn shared_buffers(add: &mut impl FnMut(&str, Spec)) {
    let causal = [("unidirectional", i(1))];
    let of = |masked: [&str; 2], outputs: &[&str], attrs: &[(&str, Attr)]| {
        let [mask, added] = masked;
        let operands = ["A", "A", "A", "", mask, added, "BK", "BV", "N"];
        apart(&operands, outputs, attrs).inits(&[past_length()])
    };
    let outputs = ["Y", "RK", "RV"];
    add("MultiHeadAttentionShared", of(["", ""], &outputs, &[]));
    let mut masked = of(["M", "E"], &outputs, &[]);
    masked
        .inits
        .extend(named(&mask(&[2, 5], &[1, 0, 1, 1, 0, 0, 1, 1, 0, 1])));
    add("MultiHeadAttentionSharedMask", masked);
    let mut ends = of(["M", ""], &outputs, &[]);
    ends.inits.extend(named(&mask(&[2], &[4, 5])));
    add("MultiHeadAttentionSharedEnds", ends);
    add(
        "MultiHeadAttentionSharedCausal",
        of(["", ""], &["R", "RK", "Y"], &causal),
    );
    // The run alone knows how much is past.
    let counted = |spec: Spec| {
        let mut spec = Spec {
            inits: Vec::new(),
            ..spec
        };
        spec.inputs.extend(named(&[("G", int64(&[1], &[2]))]));
        spec.nodes
            .insert(0, node("Cast", &["G"], &["N"], &[to(INT32)]));
        spec
    };
    add(
        "MultiHeadAttentionSharedGiven",
        counted(of(["", ""], &outputs, &[])),
    );
    let scores = ["R", "RK", "RV", "Y"];
    add("MultiHeadAttentionSharedScores", of(["", ""], &scores, &[]));
    add(
        "MultiHeadAttentionSharedScoresGiven",
        counted(of(["", ""], &scores, &[])).counted(),
    );

    // onnxruntime's CPU shares no buffer of an `Attention`, but one of the
    // `MultiHeadAttention` it is of the rows it projects.
    let whole = |outputs: &[&str]| {
        let share = [&causal[..], &[("past_present_share_buffer", i(1))]].concat();
        let operands = ["A", "W", "B", "", "BP", "", "N"];
        let mut spec = projecting(&operands, outputs, &share).inits(&[past_length()]);
        let rows = ["Q", "K", "V", "", "", "", "PK", "PV", "N"];
        let mut nodes = projected_apart(&["PK", "PV"]);
        nodes.extend(apart(&rows, &[outputs[0], "RK", "RV"], &causal).nodes);
        nodes.extend(stacked(outputs[1]));
        spec.oracle = Some(Oracle {
            inits: Some([spec.inits.clone(), whole_numbers()].concat()),
            nodes: Some(nodes),
            ..Oracle::default()
        });
        spec
    };
    add("ContribAttentionShared", whole(&["Y", "R"]));
    add("ContribAttentionSharedPresent", whole(&["R", "Y"]));
}

/// The numbers the nodes of `projected_apart` and `stacked` read.
fn whole_numbers() -> super::Named {
    named(&[
        ("I0", int64(&[], &[0])),
        ("I1", int64(&[], &[1])),
        ("U", int64(&[1], &[0])),
    ])
}

/// The nodes that project `A` by `W` and `B` into `Q`, `K` and `V`, and split the
/// buffer `BP` into `past`, its keys and its values.
fn projected_apart(past: &[&str; 2]) -> Vec<loam_oracle::model::Node> {
    vec![
        node("MatMul", &["A", "W"], &["AW"], &[]),
        node("Add", &["AW", "B"], &["AB"], &[]),
        node("Split", &["AB"], &["Q", "K", "V"], &[("axis", i(2))]),
        node("Gather", &["BP", "I0"], &[past[0]], &[]),
        node("Gather", &["BP", "I1"], &[past[1]], &[]),
    ]
}

/// The nodes that stack the presents `RK` and `RV` into `present`.
fn stacked(present: &str) -> Vec<loam_oracle::model::Node> {
    vec![
        node("Unsqueeze", &["RK", "U"], &["UK"], &[]),
        node("Unsqueeze", &["RV", "U"], &["UV"], &[]),
        node("Concat", &["UK", "UV"], &[present], &[("axis", i(0))]),
    ]
}

/// Attentions of a search of 2 beams, whose second read its first two tokens of
/// both. Only the entries of the past are read.
fn searches(add: &mut impl FnMut(&str, Spec)) {
    let sources = [0, 1, 1, 1, 0, 1, 1, 0, 0, 0, 1, 0];
    let given = [
        past_length(),
        ("I", integers(INT32, &[1], &[2])),
        ("C", integers(INT32, &[1, 2, 6], &sources)),
    ];
    let share = [("past_present_share_buffer", i(1))];
    let shapes: [(&str, &[i64]); 7] = [
        ("A", &[2, 1, 4]),
        ("K", &[2, 1, 4]),
        ("V", &[2, 1, 4]),
        ("E", &[2, 1, 1, 3]),
        ("BK", &[2, 2, 6, 2]),
        ("BV", &[2, 2, 6, 2]),
        ("X", &[2, 1, 5]),
    ];
    let op = "com.microsoft.DecoderMaskedMultiHeadAttention";
    let of = |operands: [&str; 7], outputs: &[&str]| {
        let operands = [&operands[..], &["N", "I", "C"]].concat();
        attending(op, &shapes, &operands, outputs, &share).inits(&given)
    };
    let plain = ["A", "K", "V", "", "", "BK", "BV"];
    let outputs = ["Y", "RK", "RV"];
    add("DecoderMultiHeadBeams", of(plain, &outputs));
    add("DecoderMultiHeadBeamsPresent", of(plain, &["R", "RK", "Y"]));
    let mut masked = of(["A", "K", "V", "M", "E", "BK", "BV"], &outputs);
    masked
        .inits
        .extend(named(&mask(&[2, 3], &[0, 1, 1, 1, 0, 1])));
    add("DecoderMultiHeadBeamsMasked", masked);
    let mut scores = of(plain, &["R", "RK", "RV", "Y"]);
    scores.nodes[0].attrs.push(("output_qk".into(), i(1)));
    add("DecoderMultiHeadBeamsScores", scores);

    // onnxruntime computes this one on CUDA alone, as it does the one above of
    // the rows it projects.
    let shapes: [(&str, &[i64]); 4] = [
        ("A", &[2, 1, 5]),
        ("W", &[5, 12]),
        ("B", &[12]),
        ("BP", &[2, 2, 2, 6, 2]),
    ];
    let operands = ["A", "W", "B", "", "BP", "", "N", "I", "C"];
    let own = "com.microsoft.DecoderMaskedSelfAttention";
    let mut projected = attending(own, &shapes, &operands, &["Y", "R"], &share).inits(&given);
    let mut nodes = projected_apart(&["BK", "BV"]);
    let rows = ["Q", "K", "V", "", "", "BK", "BV"];
    nodes.extend(of(rows, &outputs).nodes);
    projected.oracle = Some(Oracle {
        inits: Some([projected.inits.clone(), whole_numbers()].concat()),
        nodes: Some(nodes),
        ..Oracle::default()
    });
    add("DecoderSelfBeams", projected);
}

/// `MRotaryEmbedding` of 2 batches of 3 tokens, by tables of 6 positions.
fn multimodal_rotations(add: &mut impl FnMut(&str, Spec)) {
    let turned = |x: T, half: i64, section: [i64; 3], attrs: &[(&str, Attr)]| {
        let positions = [0, 1, 2, 3, 1, 5, 4, 0, 1, 2, 2, 0, 5, 3, 3, 1, 0, 4];
        let attrs = [attrs, &[("mrope_section", ints(&section))]].concat();
        Spec::new(
            &[("A", x), ("B", float(&[6, half])), ("C", float(&[6, half]))],
            one(
                "com.microsoft.MRotaryEmbedding",
                &["A", "P", "B", "C"],
                &attrs,
            ),
        )
        .inits(&[("P", int64(&[3, 2, 3], &positions))])
        .microsoft()
    };
    let by_head = |width: i64| float(&[2, 2, 3, width]);
    let layout = ("mrope_layout", i(1));
    add("MRotary", turned(by_head(8), 4, [2, 1, 1], &[]));
    add(
        "MRotaryInterleaved",
        turned(by_head(12), 6, [2, 2, 2], std::slice::from_ref(&layout)),
    );
    add(
        "MRotaryInterleavedUneven",
        turned(by_head(16), 8, [4, 2, 2], &[layout]),
    );
    add(
        "MRotaryPairs",
        turned(by_head(8), 4, [2, 1, 1], &[("interleaved", i(1))]),
    );
    add(
        "MRotaryPacked",
        turned(
            float(&[2, 3, 20]),
            4,
            [2, 0, 2],
            &[("num_heads", i(2)), ("rotary_embedding_dim", i(8))],
        ),
    );
    add(
        "MRotaryHalf",
        over_halves(turned(by_head(8), 4, [2, 1, 1], &[]), &["A", "B", "C"]),
    );
}

/// `GemmaRotaryEmbedding` of 2 batches, 2 heads and 3 tokens, which onnxruntime
/// computes on CUDA alone, by the script its documentation defines it with.
fn gemma_rotations(add: &mut impl FnMut(&str, Spec)) {
    let turned = ["B", "C", "D", "E"];
    let mut inputs = vec![("A", float(&[2, 3, 4]))];
    inputs.extend(turned.map(|n| (n, small(&[2, 2, 3, 4]))));
    for (name, outputs, [x, across]) in [
        ("GemmaRotaryQueries", ["Y", "R"], ["HB", "HC"]),
        ("GemmaRotaryKeys", ["R", "Y"], ["HD", "HE"]),
    ] {
        let one = node(
            "com.microsoft.GemmaRotaryEmbedding",
            &["A", "B", "C", "D", "E"],
            &outputs,
            &[],
        );
        let mut case = over_halves(Spec::new(&inputs, vec![one]).microsoft(), &turned);
        let oracle = case.oracle.as_mut().expect("over_halves states a graph");
        oracle.inits = Some(named(&[("U", int64(&[1], &[1]))]));
        let nodes = oracle.nodes.as_mut().expect("over_halves states its nodes");
        nodes.pop();
        // onnxruntime multiplies halves in f32 and keeps the product as it is
        // where an addition follows, so each step is written with its rounding.
        for (wave, x, product) in [("Cos", x, "P"), ("Sin", across, "Q")] {
            let names = ["", "H", "F", "U", "W", "M", "R"].map(|step| format!("{wave}{step}"));
            let [real, half, wide, rows, given, exact, rounded] = names.each_ref();
            nodes.extend([
                node(wave, &["A"], &[real], &[]),
                node("Cast", &[real], &[half], &[to(FLOAT16)]),
                node("Cast", &[half], &[wide], &[to(FLOAT)]),
                node("Unsqueeze", &[wide, "U"], &[rows], &[]),
                node("Cast", &[x], &[given], &[to(FLOAT)]),
                node("Mul", &[given, rows], &[exact], &[]),
                node("Cast", &[exact], &[rounded], &[to(FLOAT16)]),
                node("Cast", &[rounded], &[product], &[to(FLOAT)]),
            ]);
        }
        nodes.push(node("Add", &["P", "Q"], &["S"], &[]));
        nodes.push(node("Cast", &["S"], &["Y"], &[to(FLOAT16)]));
        add(name, case.summed_within(FUSED));
    }
}
