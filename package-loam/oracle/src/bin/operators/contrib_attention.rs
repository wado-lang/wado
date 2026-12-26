//! The cases of the attentions onnxruntime's transformer optimizer writes.

use loam_oracle::model::{Attr, INT32, node};

use super::{
    Oracle, Spec, T, count, f, float, floats, halves, i, int64, integers, ints, named, one,
    over_halves,
};

/// What a masked score takes where a case shows how it is taken: of the size of
/// a score, so that adding it and writing it part.
const FILL: f64 = -1.5;

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    projected(add);
    given_apart(add);
    multimodal_rotations(add);
}

/// Floats of at most a half, whose scores a softmax takes without magnifying
/// how each was rounded.
fn small(dims: &[i64]) -> T {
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
    let shapes: [(&str, &[i64]); 5] = [
        ("A", &[2, 3, 5]),
        ("W", &[5, 12]),
        ("B", &[12]),
        ("P", &[2, 2, 2, 2, 2]),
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
    add(
        "ContribAttentionAdded",
        projecting(&["A", "W", "B", "", "", "E"], &["Y"], &[]),
    );
    let past = ["A", "W", "B", "", "P"];
    add(
        "ContribAttentionPast",
        projecting(&past, &["Y", "R"], std::slice::from_ref(&causal)),
    );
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

/// `MultiHeadAttention` of 2 batches, 3 queries over 5 keys.
fn apart(operands: &[&str], outputs: &[&str], attrs: &[(&str, Attr)]) -> Spec {
    let shapes: [(&str, &[i64]); 11] = [
        ("A", &[2, 3, 4]),
        ("K", &[2, 5, 4]),
        ("V", &[2, 5, 6]),
        ("B", &[14]),
        ("E", &[2, 1, 3, 5]),
        ("KV", &[2, 5, 2, 2, 2]),
        ("KH", &[2, 2, 5, 2]),
        ("VH", &[2, 2, 5, 2]),
        ("PK", &[2, 2, 2, 2]),
        ("PV", &[2, 2, 2, 2]),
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
    let causal = ("unidirectional", i(1));
    add("MultiHeadAttention", apart(&plain, &["Y"], &[]));
    add(
        "MultiHeadAttentionBias",
        apart(&["A", "K", "V", "B"], &["Y"], &[]),
    );
    add(
        "MultiHeadAttentionScale",
        apart(&plain, &["Y"], &[("scale", f(0.25))]),
    );
    // Of more keys than queries, onnxruntime lets the last query attend them
    // all, against "every token can only attend to previous tokens". So the
    // causal cases have a key for each query.
    add(
        "MultiHeadAttentionCausal",
        apart(&["A", "A", "A"], &["Y"], std::slice::from_ref(&causal)),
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
    let past = ["A", "A", "A", "", "", "", "PK", "PV"];
    for (name, outputs) in [
        ("Past", ["Y", "RK", "RV"]),
        ("PresentKey", ["R", "Y", "RV"]),
        ("PresentValue", ["R", "RK", "Y"]),
    ] {
        add(
            &format!("MultiHeadAttention{name}"),
            apart(&past, &outputs, std::slice::from_ref(&causal)),
        );
    }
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
