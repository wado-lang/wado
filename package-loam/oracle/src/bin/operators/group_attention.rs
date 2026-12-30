//! The cases of `GroupQueryAttention` past the kernel a backend has for it.

use loam_oracle::model::{Attr, FLOAT, INT8, INT32, UINT8};

use super::definition::{Given, apart, placed, with};
use super::{Spec, T, count, f, floated, floats, i, int32, int64, integers, node, s, to, turns};

const GROUPED: &str = "com.microsoft.GroupQueryAttention";

/// The operands by the names the cases give them, in the operator's order.
const ORDER: [&str; 17] = [
    "Q", "K", "V", "PK", "PV", "L", "T", "COS", "SIN", "P", "B", "H", "KS", "VS", "QN", "KN", "N",
];

/// The heads of the queries and of the keys, the batch, and the elements of a
/// head: onnxruntime rotates a multiple of 16 elements only.
const HEADS: [i64; 2] = [4, 2];
const BATCH: i64 = 2;
const WIDTH: i64 = 16;

/// `tokens` tokens after a cache of `past`, which `lengths` of each batch entry
/// hold.
fn given<const N: usize>(tokens: i64, past: i64, lengths: [i64; N]) -> Given {
    let batch = N as i64;
    let row = |heads: i64, from: usize| apart(&[batch, tokens, heads * WIDTH], from);
    let mut all = vec![
        ("Q", row(HEADS[0], 0)),
        ("K", row(HEADS[1], 1)),
        ("V", row(HEADS[1], 2)),
        ("L", int32(&[batch], &lengths.map(|n| n - 1))),
        ("T", int32(&[], &[past + tokens])),
    ];
    if past > 0 {
        let held = |from: usize| apart(&[batch, HEADS[1], past, WIDTH], from);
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
    let is_whole = |(name, t): &(&str, T)| *name == "PK" && t.ty != FLOAT;
    if [1, 2].contains(&at) && given.iter().any(is_whole) {
        spec.nodes[0].outputs[at] = "M".to_string();
        spec.nodes = floated(spec.nodes);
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

fn bias(batch: i64, tokens: i64, total: i64) -> T {
    let dims = [batch, 1, tokens, total];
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
    let biased = with(first.clone(), &[("B", bias(BATCH, 4, 4))]);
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
    add(
        "GqaRaggedBidirectional",
        counted(grouped(&ragged, 0, &[("causal", i(0))]), lengths),
    );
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
    // A buffer with rows to spare, and one the new row fills.
    let within = |past: i64| {
        let total = [("T", int32(&[], &[5]))];
        turned(with(given(1, past, [5, 5]), &total), None)
    };
    add("GqaShared", grouped(&within(6), 0, &rotary));
    add("GqaSharedPresentKey", grouped(&within(5), 1, &rotary));
    let total = [("T", int32(&[], &[5]))];
    let chunk = with(given(3, 6, [5]), &total);
    add("GqaSharedChunk", grouped(&chunk, 0, &[]));
    quantized(add);
    sliding(add);
}

/// `given` with a cache of `past` rows of int8, or of int4 in a uint8.
fn whole(given: Given, past: i64, ty: i32) -> Given {
    let batch = given[0].1.dims[0];
    let (width, least) = if ty == UINT8 {
        (WIDTH / 2, 0)
    } else {
        (WIDTH, -128)
    };
    let dims = [batch, HEADS[1], past, width];
    let held = |from: i64| {
        let values: Vec<i64> = (0..count(&dims) as i64)
            .map(|at| (at * 37 + from) % 256 + least)
            .collect();
        integers(ty, &dims, &values)
    };
    with(given, &[("PK", held(0)), ("PV", held(5))])
}

/// The scales of both caches, one for each or one for each element of a head,
/// and the attributes that say so.
fn scaled(given: Given, bits: i64, by_channel: bool) -> (Given, Vec<(&'static str, Attr)>) {
    let (dims, kind) = if by_channel {
        (vec![1, HEADS[1], 1, WIDTH], "PER_CHANNEL")
    } else {
        (vec![1], "PER_TENSOR")
    };
    // An int4 reaches a 16th as far as an int8.
    let unit = if bits == 4 { 64.0 } else { 1024.0 };
    let steps = |from: usize| {
        let values: Vec<f64> = (0..count(&dims))
            .map(|at| (at + from) as f64 / unit)
            .collect();
        floats(&dims, &values)
    };
    let attrs = vec![
        ("kv_cache_bit_width", i(bits)),
        ("k_quant_type", s(kind)),
        ("v_quant_type", s(kind)),
    ];
    (with(given, &[("KS", steps(1)), ("VS", steps(3))]), attrs)
}

/// A cache that holds its rows in 8 bits or in 4.
fn quantized(add: &mut impl FnMut(&str, Spec)) {
    for (name, bits, ty) in [("Int8", 8, INT8), ("Int4", 4, UINT8)] {
        // One that grows, and a buffer the new row fills: onnxruntime writes 0 in
        // the rows past it, which no query reads.
        let next = whole(given(1, 4, [5, 5]), 4, ty);
        let (next, attrs) = scaled(next, bits, false);
        add(&format!("Gqa{name}"), grouped(&next, 0, &attrs));
        add(&format!("Gqa{name}PresentKey"), grouped(&next, 1, &attrs));
        let held = with(given(1, 5, [5, 5]), &[("T", int32(&[], &[5]))]);
        let (held, attrs) = scaled(whole(held, 5, ty), bits, true);
        add(&format!("Gqa{name}ByChannel"), grouped(&held, 0, &attrs));
        add(
            &format!("Gqa{name}ByChannelPresentValue"),
            grouped(&held, 2, &attrs),
        );
    }
}

/// A cache of 4 rows that keeps a window of 3, and so drops 2 rows at a time.
fn sliding(add: &mut impl FnMut(&str, Spec)) {
    let attrs = [
        ("sliding_window_cache", i(1)),
        ("local_window_size", i(3)),
        ("do_rotary", i(1)),
    ];
    let after = |tokens: i64, lengths: [i64; 2]| {
        let longest = [("T", int32(&[], &[lengths[0].max(lengths[1])]))];
        turned(with(given(tokens, 4, lengths), &longest), None)
    };
    // The present is asked where every row of it holds a token: the others "are
    // unspecified".
    add("GqaSliding", grouped(&after(1, [3, 7]), 0, &attrs));
    let full = after(1, [6, 8]);
    add(
        "GqaSlidingPresentKey",
        counted(grouped(&full, 1, &attrs), [6, 8]),
    );
    add("GqaSlidingPrompt", grouped(&after(4, [4, 4]), 0, &attrs));
    // A chunk longer than the cache, after the 3 tokens it holds.
    let total = [("T", int32(&[], &[8])), ("B", bias(1, 5, 8))];
    let chunk = turned(with(given(5, 4, [8]), &total), None);
    add("GqaSlidingChunk", grouped(&chunk, 0, &attrs));
    add("GqaSlidingChunkPresentKey", grouped(&chunk, 1, &attrs));
    let (codes, scales) = scaled(whole(chunk, 4, INT8), 8, true);
    let both = [&attrs[..], &scales].concat();
    add("GqaSlidingInt8", grouped(&codes, 0, &both));
    add("GqaSlidingInt8PresentValue", grouped(&codes, 2, &both));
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
