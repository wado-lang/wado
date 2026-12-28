//! The cases of attention and of the rotation its queries and keys take.

use loam_oracle::model::{Attr, BOOL, Dim, FLOAT, FLOAT16, Node, node, value_info};

use super::recurrence::region;
use super::{
    Oracle, Spec, T, f, float, floated, floats, held_in, i, int64, integers, ints, named, one,
    over_halves, to,
};

/// How far an attention over halves may sit from onnxruntime's, which rounds each
/// step of it. A device may round once at the end.
const HALF_ROUNDED: f32 = 2e-3;

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    attentions(add);
    masks(add);
    caches(add);
    rotations(add);
    contrib_rotations(add);
    flexible_attentions(add);
}

/// `Attention` of 2 batches and 2 heads, 3 queries over 5 keys, given the
/// operands `operands` names, whose output `Y` is the one `outputs` calls it.
fn attending(operands: &[&str], outputs: &[&str], attrs: &[(&str, Attr)]) -> Spec {
    let given = [
        ("A", float(&[2, 2, 3, 4])),
        ("K", float(&[2, 2, 5, 4])),
        ("V", float(&[2, 2, 5, 3])),
        ("B", float(&[2, 1, 3, 5])),
        ("PK", float(&[2, 2, 2, 4])),
        ("PV", float(&[2, 2, 2, 3])),
    ];
    let read: Vec<(&str, T)> = given
        .into_iter()
        .filter(|(n, _)| operands.contains(n))
        .collect();
    Spec::new(&read, vec![node("Attention", operands, outputs, attrs)]).opset(23)
}

/// Which of 3 queries attend which of 5 keys, the second none.
fn seen() -> T {
    integers(
        BOOL,
        &[3, 5],
        &[1, 1, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 1],
    )
}

fn attentions(add: &mut impl FnMut(&str, Spec)) {
    let plain = ["A", "K", "V"];
    add("Attention", attending(&plain, &["Y"], &[]));
    add(
        "AttentionScaled",
        attending(&plain, &["Y"], &[("scale", f(0.25))]),
    );
    add(
        "AttentionSoftcap",
        attending(&plain, &["Y"], &[("softcap", f(2.0))]),
    );
    add(
        "AttentionSoftmaxPrecision",
        attending(&plain, &["Y"], &[("softmax_precision", i(FLOAT16.into()))]),
    );
    let packed = |q: i64, kv: i64| {
        Spec::new(
            &[
                ("A", float(&[2, 3, 4 * q])),
                ("K", float(&[2, 5, 4 * kv])),
                ("V", float(&[2, 5, 3 * kv])),
            ],
            one(
                "Attention",
                &plain,
                &[("q_num_heads", i(q)), ("kv_num_heads", i(kv))],
            ),
        )
        .opset(23)
    };
    add("AttentionPacked", packed(2, 2));
    add("AttentionGrouped", packed(4, 2));
    add("AttentionMultiQuery", packed(3, 1));
    let half = |name: &str, back: &str| node("Cast", &[name], &[back], &[to(FLOAT16)]);
    add(
        "AttentionF16",
        Spec::new(
            &[
                ("A", float(&[1, 2, 3, 4])),
                ("K", float(&[1, 2, 5, 4])),
                ("V", float(&[1, 2, 5, 3])),
            ],
            floated(vec![
                half("A", "AH"),
                half("K", "KH"),
                half("V", "VH"),
                node("Attention", &["AH", "KH", "VH"], &["M"], &[]),
            ]),
        )
        .opset(23)
        .summed_within(HALF_ROUNDED),
    );
}

fn masks(add: &mut impl FnMut(&str, Spec)) {
    let masked = ["A", "K", "V", "S"];
    let causal = ("is_causal", i(1));
    let softcap = ("softcap", f(2.0));
    add(
        "AttentionCausal",
        attending(&["A", "K", "V"], &["Y"], std::slice::from_ref(&causal)),
    );
    add(
        "AttentionMask",
        attending(&masked, &["Y"], &[]).inits(&[("S", seen())]),
    );
    add(
        "AttentionMaskCausal",
        attending(&masked, &["Y"], std::slice::from_ref(&causal)).inits(&[("S", seen())]),
    );
    add(
        "AttentionBias",
        attending(&["A", "K", "V", "B"], &["Y"], &[]),
    );
    let scores = |mode: i64, name: &str| {
        let staged = [softcap.clone(), ("qk_matmul_output_mode", i(mode))];
        node("Attention", &masked, &["R", "", "", name], &staged)
    };
    let staged = |mode: i64| {
        let mut spec = attending(&masked, &["Y"], &[]).inits(&[("S", seen())]);
        spec.nodes = vec![scores(mode, "Y")];
        spec
    };
    add("AttentionScoresRaw", staged(0));
    add("AttentionScoresCapped", staged(1));
    add("AttentionScoresSoftmax", staged(3));
    // onnxruntime writes the lowest f32 where the specification writes `-inf`.
    let lowest = Oracle {
        inits: Some(named(&[
            ("S", seen()),
            ("I", floats(&[], &[f64::NEG_INFINITY])),
        ])),
        nodes: Some(vec![
            scores(1, "C"),
            node("Where", &["S", "C", "I"], &["Y"], &[]),
        ]),
        ..Oracle::default()
    };
    add(
        "AttentionScoresBiased",
        Spec {
            oracle: Some(lowest),
            ..staged(2)
        },
    );
    // onnxruntime takes no mask shorter than the keys and no window, but the
    // mask over all 5 keys that either stands for.
    let as_mask = |spec: Spec, seen: [i64; 15]| Spec {
        oracle: Some(Oracle {
            inits: Some(vec![("S".into(), integers(BOOL, &[3, 5], &seen))]),
            nodes: Some(vec![node("Attention", &masked, &["Y"], &[])]),
            opset: Some(23),
            ..Oracle::default()
        }),
        ..spec
    };
    let short = integers(BOOL, &[3, 3], &[1, 1, 0, 0, 1, 1, 1, 0, 1]);
    add(
        "AttentionShortMask",
        as_mask(
            attending(&masked, &["Y"], &[])
                .inits(&[("S", short)])
                .opset(24),
            [1, 1, 0, 0, 0, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0],
        ),
    );
    let valid = [("N", int64(&[2], &[4, 2]))];
    let padded = ["A", "K", "V", "", "", "", "N"];
    add(
        "AttentionPadded",
        attending(&padded, &["Y"], &[]).inits(&valid).opset(24),
    );
    add(
        "AttentionPaddedCausal",
        attending(&padded, &["Y"], &[causal])
            .inits(&valid)
            .opset(24),
    );
    let window = |[left, right]: [i64; 2], seen: [i64; 15]| {
        let bounds = [
            ("left_window_size", i(left)),
            ("right_window_size", i(right)),
        ];
        as_mask(attending(&["A", "K", "V"], &["Y"], &bounds).opset(25), seen)
    };
    add(
        "AttentionWindow",
        window([1, 1], [1, 1, 0, 0, 0, 1, 1, 1, 0, 0, 0, 1, 1, 1, 0]),
    );
    add(
        "AttentionWindowLeft",
        window([0, -1], [1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 0, 0, 1, 1, 1]),
    );
}

fn caches(add: &mut impl FnMut(&str, Spec)) {
    let cached = ["A", "K", "V", "", "PK", "PV"];
    for (name, outputs) in [
        ("Past", ["Y", "RK", "RV"]),
        ("PresentKey", ["R", "Y", "RV"]),
        ("PresentValue", ["R", "RK", "Y"]),
    ] {
        add(
            &format!("Attention{name}"),
            attending(&cached, &outputs, &[("is_causal", i(1))]),
        );
    }
}

/// onnxruntime's `RotaryEmbedding`, by tables of 6 positions.
fn contrib_rotations(add: &mut impl FnMut(&str, Spec)) {
    let rotated = |x: T, start: bool, attrs: &[(&str, Attr)]| {
        let positions = if start {
            int64(&[1], &[2])
        } else {
            int64(&[2, 3], &[0, 1, 2, 3, 1, 5])
        };
        let names = ["A", "P", "B", "C"];
        Spec::new(
            &[("A", x), ("B", float(&[6, 2])), ("C", float(&[6, 2]))],
            one("com.microsoft.RotaryEmbedding", &names, attrs),
        )
        .inits(&[("P", positions)])
        .microsoft()
    };
    let partial = [
        ("num_heads", i(2)),
        ("rotary_embedding_dim", i(4)),
        ("interleaved", i(1)),
    ];
    let by_head = || float(&[2, 2, 3, 4]);
    add("ContribRotary", rotated(by_head(), false, &[]));
    add("ContribRotaryStart", rotated(by_head(), true, &[]));
    add(
        "ContribRotaryPacked",
        rotated(float(&[2, 3, 8]), false, &[]),
    );
    add(
        "ContribRotaryPackedPartial",
        rotated(float(&[2, 3, 12]), true, &partial),
    );
    add(
        "ContribRotaryScale",
        rotated(by_head(), false, &[("scale", f(0.5))]),
    );
    add(
        "ContribRotaryRagged",
        rotated(by_head(), false, &[("is_packed_batching", i(1))]),
    );
    add(
        "ContribRotaryHalf",
        over_halves(rotated(by_head(), false, &[]), &["A", "B", "C"]),
    );
}

fn rotations(add: &mut impl FnMut(&str, Spec)) {
    // 2 batches of 3 tokens, `half` pairs of each head turned.
    let rotated = |x: T, half: i64, attrs: &[(&str, Attr)]| {
        let table = [2, 3, half];
        Spec::new(
            &[("A", x), ("C", float(&table)), ("S", float(&table))],
            one("RotaryEmbedding", &["A", "C", "S"], attrs),
        )
        .opset(23)
    };
    let interleaved = ("interleaved", i(1));
    let partial = ("rotary_embedding_dim", i(4));
    let heads = ("num_heads", i(2));
    add("RotaryEmbedding", rotated(float(&[2, 2, 3, 4]), 2, &[]));
    add(
        "RotaryEmbeddingInterleaved",
        rotated(float(&[2, 2, 3, 4]), 2, std::slice::from_ref(&interleaved)),
    );
    add(
        "RotaryEmbeddingPartial",
        rotated(float(&[2, 2, 3, 6]), 2, std::slice::from_ref(&partial)),
    );
    add(
        "RotaryEmbeddingPacked",
        rotated(float(&[2, 3, 8]), 2, std::slice::from_ref(&heads)),
    );
    add(
        "RotaryEmbeddingPackedPartial",
        rotated(float(&[2, 3, 12]), 2, &[heads, interleaved, partial]),
    );
    add(
        "RotaryEmbeddingPlaced",
        Spec::new(
            &[
                ("A", float(&[2, 2, 3, 4])),
                ("C", float(&[6, 2])),
                ("S", float(&[6, 2])),
            ],
            one("RotaryEmbedding", &["A", "C", "S", "P"], &[]),
        )
        .inits(&[("P", int64(&[2, 3], &[0, 1, 2, 3, 1, 5]))])
        .opset(23),
    );
}

/// A graph that modifies the `x` it takes into the `y` it gives, each of the
/// element `held`: `nodes`, written over the names they are given.
#[derive(Clone, Copy)]
struct Modifier {
    held: i32,
    nodes: fn(x: &str, y: &str) -> Vec<Node>,
}

impl Modifier {
    fn attr(&self) -> Attr {
        let named = |name: &str| {
            let dims = [2, 4, 3, 5].map(Dim::Value);
            vec![value_info(name, self.held, Some(&dims))]
        };
        region("modifier", &(self.nodes)("x", "y"), named("x"), named("y"))
    }
}

/// `FlexAttention` of 4 query heads over `groups` key heads, 3 queries over 5
/// keys, over floats held in `element`. No onnxruntime runs it, so this one runs
/// its definition: `Scores = (Q @ K^T) * scale`, `score_mod(Scores)`,
/// `Softmax(Scores, axis=-1)`, `prob_mod(Probs)` and `Y = Probs @ V`.
fn flexible(
    groups: i64,
    element: i32,
    attrs: &[(&'static str, Attr)],
    mods: [Option<Modifier>; 2],
) -> Spec {
    let mut all = attrs.to_vec();
    let mut factor = 0.5;
    let mut precision = FLOAT;
    for (name, value) in attrs {
        match (*name, value) {
            ("scale", Attr::Float(v)) => factor = *v,
            ("softmax_precision", Attr::Int(v)) => precision = *v as i32,
            _ => {}
        }
    }
    let names = ["score_mod", "prob_mod"];
    for (name, held) in names.into_iter().zip(&mods) {
        all.extend(held.iter().map(|m| (name, m.attr())));
    }
    let seen = [("M", seen())];
    let mut case = Spec::new(
        &[
            ("A", float(&[2, 4, 3, 4])),
            ("K", float(&[2, groups, 5, 4])),
            ("V", float(&[2, groups, 5, 3])),
        ],
        one("ai.onnx.preview.FlexAttention", &["A", "K", "V"], &all),
    )
    .inits(&seen);
    case.domains = vec![("ai.onnx.preview", 1)];
    // "query head `h` uses K/V head `floor(h / group_size)`".
    let shared: Vec<i64> = (0..4).map(|h| h * groups / 4).collect();
    let heads = [("axis", i(1))];
    let mut nodes = vec![
        node("Gather", &["WK", "G"], &["KG"], &heads),
        node("Gather", &["WV", "G"], &["VG"], &heads),
        node(
            "Transpose",
            &["KG"],
            &["KT"],
            &[("perm", ints(&[0, 1, 3, 2]))],
        ),
        node("MatMul", &["WA", "KT"], &["P"], &[]),
        node("Mul", &["P", "S"], &["Q"], &[]),
        node("Cast", &["Q"], &["scores"], &[to(precision)]),
    ];
    let modified = |nodes: &mut Vec<Node>, at: usize, x: &'static str, y: &'static str| {
        let Some(m) = &mods[at] else {
            return x;
        };
        nodes.extend((m.nodes)(x, y));
        y
    };
    let scores = modified(&mut nodes, 0, "scores", "modified_scores");
    nodes.push(node("Softmax", &[scores], &["probs"], &[("axis", i(-1))]));
    let probs = modified(&mut nodes, 1, "probs", "modified_probs");
    nodes.push(node("Cast", &[probs], &["read"], &[to(FLOAT)]));
    nodes.push(node("MatMul", &["read", "VG"], &["R"], &[]));
    nodes.push(node("Cast", &["R"], &["RH"], &[to(element)]));
    nodes.push(node("Cast", &["RH"], &["Y"], &[to(FLOAT)]));
    held_in(
        case,
        |_| element,
        &[
            ("G", int64(&[4], &shared)),
            ("S", floats(&[], &[factor])),
            seen[0].clone(),
        ],
        &nodes,
    )
}

fn flexible_attentions(add: &mut impl FnMut(&str, Spec)) {
    // "writing masked positions as -inf (or a large negative value ...)", by a
    // mask of the graph around it.
    let masked = || Modifier {
        held: FLOAT,
        nodes: |x, y| {
            let [low, kept] = ["low", "kept"].map(|n| format!("{x}_{n}"));
            vec![
                node("Constant", &[], &[&low], &[("value_float", f(-1e9))]),
                node("Where", &["M", x, &low], &[&kept], &[]),
                node("Identity", &[&kept], &[y], &[]),
            ]
        },
    };
    let rooted = |held: i32| Modifier {
        held,
        nodes: |x, y| {
            let kept = format!("{x}_kept");
            vec![
                node("Abs", &[x], &[&kept], &[]),
                node("Sqrt", &[&kept], &[y], &[]),
            ]
        },
    };
    add("FlexAttention", flexible(4, FLOAT, &[], [None, None]));
    add(
        "FlexAttentionScaled",
        flexible(4, FLOAT, &[("scale", f(0.25))], [None, None]),
    );
    add(
        "FlexAttentionGrouped",
        flexible(2, FLOAT, &[], [None, None]),
    );
    add(
        "FlexAttentionScores",
        flexible(2, FLOAT, &[], [Some(masked()), None]),
    );
    add(
        "FlexAttentionProbs",
        flexible(4, FLOAT, &[], [None, Some(rooted(FLOAT))]),
    );
    // Both name their tensors alike.
    add(
        "FlexAttentionBoth",
        flexible(4, FLOAT, &[], [Some(masked()), Some(rooted(FLOAT))]),
    );
    add(
        "FlexAttentionHalf",
        flexible(4, FLOAT16, &[], [Some(masked()), None]),
    );
    add(
        "FlexAttentionPrecision",
        flexible(
            4,
            FLOAT,
            &[("softmax_precision", i(i64::from(FLOAT16)))],
            [Some(rooted(FLOAT16)), None],
        )
        .summed_within(HALF_ROUNDED),
    );
}
