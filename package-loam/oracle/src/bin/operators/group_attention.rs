//! The cases of `GroupQueryAttention` past the kernel a backend has for it.

use loam_oracle::model::{Attr, INT32};

use super::definition::{Given, apart, placed, with};
use super::{Spec, T, count, f, floats, i, int32, int64, node, to, turns};

const GROUPED: &str = "com.microsoft.GroupQueryAttention";

/// The operands by the names the cases give them, in the operator's order.
const ORDER: [&str; 17] = [
    "Q", "K", "V", "PK", "PV", "L", "T", "COS", "SIN", "P", "B", "H", "", "", "QN", "KN", "N",
];

/// The heads of the queries and of the keys, the batch, and the elements of a
/// head: onnxruntime rotates a multiple of 16 elements only.
const HEADS: [i64; 2] = [4, 2];
const BATCH: i64 = 2;
const WIDTH: i64 = 16;

/// `tokens` tokens after a cache of `past`, which `lengths` of each batch entry
/// hold.
fn given(tokens: i64, past: i64, lengths: [i64; 2]) -> Given {
    let row = |heads: i64, from: usize| apart(&[BATCH, tokens, heads * WIDTH], from);
    let mut all = vec![
        ("Q", row(HEADS[0], 0)),
        ("K", row(HEADS[1], 1)),
        ("V", row(HEADS[1], 2)),
        ("L", int32(&[BATCH], &lengths.map(|n| n - 1))),
        ("T", int32(&[], &[past + tokens])),
    ];
    if past > 0 {
        let held = |from: usize| apart(&[BATCH, HEADS[1], past, WIDTH], from);
        all.extend([("PK", held(3)), ("PV", held(4))]);
    }
    all
}

/// The attention of `given`, whose output `at` is `Y`.
fn grouped(given: &Given, at: usize, attrs: &[(&'static str, Attr)]) -> Spec {
    let mut all = vec![("num_heads", i(HEADS[0])), ("kv_num_heads", i(HEADS[1]))];
    all.extend_from_slice(attrs);
    // onnxruntime computes no cache where the node names none.
    let mut spec = placed(GROUPED, &ORDER, given, [at, 3], &all);
    while spec.nodes[0].inputs.last().is_some_and(String::is_empty) {
        spec.nodes[0].inputs.pop();
    }
    spec
}

/// `given` with the tables that turn 8 positions, and those of each token.
fn turned(given: Given, positions: Option<[&[i64]; 2]>) -> Given {
    let tables = [
        ("COS", turns([8, WIDTH / 2], f64::cos)),
        ("SIN", turns([8, WIDTH / 2], f64::sin)),
    ];
    let mut all = with(given, &tables);
    if let Some(rows) = positions {
        all.push(("P", int64(&[BATCH, rows[0].len() as i64], &rows.concat())));
    }
    all
}

/// `spec` whose `lengths` only the run knows.
fn counted(spec: Spec, lengths: [i64; 2]) -> Spec {
    let fed = int64(&[BATCH], &lengths.map(|n| n - 1));
    let mut nodes = vec![node("Cast", &["M"], &["L"], &[to(INT32)])];
    nodes.extend(spec.nodes.iter().cloned());
    let mut inputs = spec.inputs.clone();
    inputs.push(("M".to_string(), fed));
    let inits = spec
        .inits
        .iter()
        .filter(|(n, _)| n != "L")
        .cloned()
        .collect();
    Spec {
        inputs,
        inits,
        nodes,
        ..spec
    }
}

/// A chunk of `tokens` of which each batch entry holds `valid`, after the
/// `cached` ones of a cache of `past`, each token at one of `positions` where
/// they are given. The rows of padding, which the documentation leaves open, are
/// 0. "For every valid row the result equals that of the same call with an
/// unpadded chunk", which judges it an entry at a time: the onnxruntime the
/// oracle runs takes no `query_seqlens`.
fn chunked(
    [tokens, past]: [i64; 2],
    [valid, cached]: [[i64; 2]; 2],
    positions: Option<[&[i64]; 2]>,
) -> Spec {
    let attrs = [("do_rotary", i(1))];
    let hidden = HEADS[0] * WIDTH;
    let lengths = [0, 1].map(|b| cached[b] + valid[b]);
    let longest = ("T", int32(&[], &[lengths[0].max(lengths[1])]));
    let mut all = turned(with(given(tokens, past, lengths), &[longest]), positions);
    let unpadded = grouped(&all, 0, &attrs).nodes[0].clone();
    all.push(("N", int32(&[BATCH], &valid)));
    let mut spec = counted(grouped(&all, 0, &attrs), lengths);
    let last = spec.nodes.last_mut().expect("the case has a node");
    last.outputs[0] = "All".to_string();
    spec.nodes.push(node("Mul", &["All", "Kept"], &["Y"], &[]));
    let kept: Vec<f64> = valid
        .iter()
        .flat_map(|n| (0..tokens).map(move |t| if t < *n { 1.0 } else { 0.0 }))
        .collect();
    let kept = floats(&[BATCH, tokens, 1], &kept);
    spec.inits.push(("Kept".to_string(), kept));

    let mut nodes = Vec::new();
    let mut inits = vec![("Axes".to_string(), int64(&[2], &[0, 1]))];
    inits.push(("CacheAxes".to_string(), int64(&[2], &[0, 2])));
    for b in 0..2 {
        let entry = b as i64;
        let named = |name: &str| format!("{name}{b}");
        let mut own = unpadded.clone();
        let mut parts = vec![
            (0, valid[b], "Axes"),
            (1, valid[b], "Axes"),
            (2, valid[b], "Axes"),
            (3, cached[b], "CacheAxes"),
            (4, cached[b], "CacheAxes"),
        ];
        if positions.is_some() {
            parts.push((9, valid[b], "Axes"));
        }
        for (at, count, axes) in parts {
            let whole = own.inputs[at].clone();
            let [from, to, cut] = ["From", "To", "Cut"].map(|n| named(&format!("{n}{at}")));
            inits.push((from.clone(), int64(&[2], &[entry, 0])));
            inits.push((to.clone(), int64(&[2], &[entry + 1, count])));
            nodes.push(node("Slice", &[&whole, &from, &to, axes], &[&cut], &[]));
            own.inputs[at] = cut;
        }
        inits.push((named("Last"), int32(&[1], &[lengths[b] - 1])));
        inits.push((named("Total"), int32(&[], &[lengths[b]])));
        own.inputs[5] = named("Last");
        own.inputs[6] = named("Total");
        own.outputs = ["Own", "Key", "Value"].map(named).to_vec();
        nodes.push(own);
        let padding = [1, tokens - valid[b], hidden];
        inits.push((
            named("Zeros"),
            floats(&padding, &vec![0.0; count(&padding)]),
        ));
        nodes.push(node(
            "Concat",
            &[&named("Own"), &named("Zeros")],
            &[&named("Entry")],
            &[("axis", i(1))],
        ));
    }
    nodes.push(node(
        "Concat",
        &["Entry0", "Entry1"],
        &["Y"],
        &[("axis", i(0))],
    ));
    let inits: Vec<(&str, T)> = inits.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
    spec.by(&inits, nodes)
}

fn bias(tokens: i64, total: i64) -> T {
    let dims = [BATCH, 1, tokens, total];
    let values: Vec<f64> = (0..count(&dims))
        .map(|i| ((i * 5) % 7) as f64 / 4.0 - 0.75)
        .collect();
    floats(&dims, &values)
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let rotary = [("do_rotary", i(1))];
    let interleaved = [("do_rotary", i(1)), ("rotary_interleaved", i(1))];

    // One token of each entry, at a position of its own.
    let next = turned(given(1, 4, [5, 5]), Some([&[2], &[6]]));
    add("GqaPositions", grouped(&next, 0, &rotary));
    add("GqaPositionsPresentKey", grouped(&next, 1, &rotary));
    let prompt = turned(given(3, 0, [3, 3]), Some([&[1, 2, 5], &[0, 3, 4]]));
    add("GqaPositionsPrompt", grouped(&prompt, 0, &rotary));
    add(
        "GqaInterleaved",
        grouped(&turned(given(1, 4, [5, 5]), None), 0, &interleaved),
    );

    let first = given(4, 0, [4, 4]);
    let smooth = [("smooth_softmax", i(1))];
    add("GqaSmooth", grouped(&first, 0, &smooth));
    let biased = with(first.clone(), &[("B", bias(4, 4))]);
    let capped = [("softcap", f(1.5)), ("local_window_size", i(3))];
    add("GqaNoPast", grouped(&biased, 0, &capped));
    for (name, stage) in [("Scores", 1), ("Chances", 2)] {
        let mut attrs = vec![("qk_output", i(stage)), ("causal", i(0))];
        attrs.push(("softcap", f(1.5)));
        add(&format!("Gqa{name}"), grouped(&biased, 3, &attrs));
    }
    let scores = [("qk_output", i(1)), ("local_window_size", i(2))];
    add("GqaCausalScores", grouped(&first, 3, &scores));

    // Each entry's cache ends where its own tokens do.
    let lengths = [3, 5];
    let ragged = given(1, 4, lengths);
    add("GqaRagged", counted(grouped(&ragged, 0, &[]), lengths));
    let turned_ragged = turned(ragged.clone(), None);
    for (name, attrs) in [("Rotary", &rotary[..]), ("Interleaved", &interleaved[..])] {
        add(
            &format!("GqaRagged{name}"),
            counted(grouped(&turned_ragged, 0, attrs), lengths),
        );
    }

    // A cache that grows past the longest entry, and a buffer where the total is
    // as long as the chunk, which is no first prompt for it.
    add("GqaQueryLengths", chunked([3, 4], [[2, 3], [2, 3]], None));
    let positions = [&[5, 6, 7][..], &[3, 1, 0]];
    add(
        "GqaQueryLengthsBuffer",
        chunked([3, 8], [[1, 1], [2, 2]], Some(positions)),
    );

    add("GqaNormalized", normalized());
}

/// The queries and the keys normalized by weights of their own, which
/// onnxruntime computes on a device alone, so the nodes it fuses judge it.
fn normalized() -> Spec {
    let weight = |from: usize| apart(&[WIDTH], from);
    let all = turned(given(1, 4, [5, 5]), None);
    let weights = [("QN", weight(3)), ("KN", weight(5))];
    let attrs = [("do_rotary", i(1)), ("k_norm_epsilon", f(0.5))];
    let plain = grouped(&all, 0, &attrs[..1]);
    let split = |x: &str, w: &str, epsilon: f64| {
        let [apart, unit, joined] = ["Apart", "Unit", "Normal"].map(|n| format!("{n}{x}"));
        vec![
            node("Reshape", &[x, "Heads"], &[&apart], &[]),
            node(
                "SimplifiedLayerNormalization",
                &[&apart, w],
                &[&unit],
                &[("axis", i(-1)), ("epsilon", f(epsilon))],
            ),
            node("Reshape", &[&unit, "Rows"], &[&joined], &[]),
        ]
    };
    let mut nodes = split("Q", "QN", 1e-6);
    nodes.extend(split("K", "KN", 0.5));
    let mut last = plain.nodes[0].clone();
    last.inputs[0] = "NormalQ".to_string();
    last.inputs[1] = "NormalK".to_string();
    nodes.push(last);
    let shapes = [
        ("Heads", int64(&[4], &[0, 0, -1, WIDTH])),
        ("Rows", int64(&[3], &[0, 0, -1])),
    ];
    grouped(&with(all, &weights), 0, &attrs).by(&shapes, nodes)
}
