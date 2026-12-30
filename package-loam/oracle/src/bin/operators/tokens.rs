//! The cases of onnxruntime's operators over runs of token ids, its hash of
//! integers, the paddings of a batch of sequences, and the merge of the indices
//! a sparse attention reads.

use loam_oracle::model::{Attr, FLOAT, INT32, INT64, UINT8, UINT32, node};

use super::quantization::{byte, scale};
use super::{
    Elements, Named, Spec, T, Values, defined, f, float, floats, i, int64, integers, operand, s, to,
};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    repeats(add);
    hashes(add);
    packed_hashes(add);
    murmurs(add);
    paddings(add);
    quantized_embeddings(add);
    merges(add);
}

/// onnxruntime's `op` over int64 tensors `fed`, each held in the element beside
/// it, where an empty name leaves an operand out. The case checks the output
/// `checked`.
fn over_ids(op: &str, fed: &[(&str, i32, T)], attrs: &[(&str, Attr)], checked: usize) -> Spec {
    let mut inputs = Vec::new();
    let mut nodes = Vec::new();
    let mut operands = Vec::new();
    for (name, element, t) in fed {
        if name.is_empty() {
            operands.push(String::new());
            continue;
        }
        let held = format!("H{name}");
        nodes.push(node("Cast", &[name], &[&held], &[to(*element)]));
        operands.push(held);
        inputs.push((*name, t.clone()));
    }
    let operands: Vec<&str> = operands.iter().map(String::as_str).collect();
    let mut outputs = ["R0", "R1", "R2", "R3"][..=checked].to_vec();
    outputs[checked] = "R";
    nodes.push(node(
        &format!("com.microsoft.{op}"),
        &operands,
        &outputs,
        attrs,
    ));
    nodes.push(node("Cast", &["R"], &["Y"], &[to(INT64)]));
    Spec::new(&inputs, nodes).out(INT64).microsoft()
}

fn repeats(add: &mut impl FnMut(&str, Spec)) {
    let ids = int64(&[2, 6], &[1, 2, 3, 1, 2, 1, 4, 1, 4, 0, 1, 4]);
    // Of two ids at the end of the first sequence only the last is repeated,
    // and the whole pair of the second.
    for (name, size) in [("", 2), ("Three", 3), ("One", 1), ("Longer", 7)] {
        let nodes = vec![node(
            "com.microsoft.NGramRepeatBlock",
            &["A", "B"],
            &["Y"],
            &[("ngram_size", i(size))],
        )];
        let fed = [("A", ids.clone()), ("B", float(&[2, 5]))];
        add(
            &format!("NGramRepeatBlock{name}"),
            Spec::new(&fed, nodes).microsoft(),
        );
    }
}

/// The multipliers, the vocabularies and the offsets of n-grams of 2 and 3 ids,
/// two heads each.
fn tables() -> [T; 3] {
    [
        int64(&[3], &[7, 1_000_003, 19]),
        int64(&[4], &[101, 13, 97, 1009]),
        int64(&[4], &[0, 101, 114, 211]),
    ]
}

fn hash_attrs(resets: bool) -> [(&'static str, Attr); 4] {
    [
        ("max_ngram_size", i(3)),
        ("n_head_per_ngram", i(2)),
        ("pad_id", i(3)),
        ("reset_on_eos", i(i64::from(resets))),
    ]
}

/// What a case of the n-gram hashes is given past the ids and the tables.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Given {
    Past,
    Offsets,
    End,
    Resets,
    Segments,
    PastSegments,
}

/// `name`, where a case is given `what`, or the empty name that leaves it out.
fn named(given: &[Given], what: Given, name: &'static str) -> &'static str {
    if given.contains(&what) { name } else { "" }
}

fn hashes(add: &mut impl FnMut(&str, Spec)) {
    use Given::{End, Offsets, Past, Resets, Segments};
    let ids = int64(&[2, 5], &[4, 9, 2, 6, 8, 5, 5, 9, 9, 1]);
    // Products past an int32, and negative ones.
    let wide = int64(
        &[2, 5],
        &[90_000, -7, 2_000_000_000, 6, -80_000, 5, 5, 9, 9, 1],
    );
    let all = [Past, Offsets, End, Resets, Segments];
    let cases: [(&str, i32, &T, &[Given], usize); 11] = [
        ("", INT64, &ids, &[], 0),
        ("I32", INT32, &ids, &[], 0),
        ("Wrapped", INT32, &wide, &[Offsets], 0),
        ("Negative", INT64, &wide, &[], 0),
        ("Past", INT32, &ids, &[Past, Offsets], 0),
        ("End", INT32, &ids, &[End], 0),
        ("Reset", INT64, &ids, &[Past, End, Resets], 0),
        ("ResetWithoutEnd", INT64, &ids, &[Past, Resets], 0),
        ("Segments", INT64, &ids, &[Past, Segments], 0),
        ("All", INT32, &ids, &all, 0),
        ("Present", INT32, &ids, &[End], 1),
    ];
    for (name, ty, ids, given, checked) in cases {
        let [multipliers, vocabularies, offsets] = tables();
        let name_of = |what, name| named(given, what, name);
        let segments = int64(&[2, 5], &[0, 0, 1, 1, 1, 0, 1, 2, 2, 2]);
        let fed = [
            ("I", ty, ids.clone()),
            ("M", ty, multipliers),
            ("V", ty, vocabularies),
            (name_of(Past, "P"), ty, int64(&[2, 2], &[9, 6, 1, 7])),
            (name_of(Offsets, "O"), ty, offsets),
            (name_of(End, "E"), ty, int64(&[], &[9])),
            (name_of(Segments, "S"), INT32, segments),
        ];
        let attrs = hash_attrs(given.contains(&Resets));
        add(
            &format!("NGramHashMapping{name}"),
            over_ids("NGramHashMapping", &fed, &attrs, checked),
        );
    }
}

fn packed_hashes(add: &mut impl FnMut(&str, Spec)) {
    use Given::{End, Offsets, Past, PastSegments, Resets, Segments};
    let all = [Past, Offsets, End, Resets, Segments, PastSegments];
    let cases: [(&str, i32, &[Given], usize); 10] = [
        ("", INT64, &[], 0),
        ("Past", INT32, &[Past, Offsets], 0),
        ("Reset", INT64, &[End, Resets], 0),
        ("Segments", INT64, &[Past, Segments], 0),
        ("All", INT32, &all, 0),
        ("Present", INT32, &[], 1),
        ("PresentPast", INT64, &[Past], 1),
        ("PresentSegments", INT32, &all, 2),
        ("Capture", INT32, &all, 3),
        ("CaptureEnd", INT64, &[Segments, End], 3),
    ];
    for (name, ty, given, checked) in cases {
        let [multipliers, vocabularies, offsets] = tables();
        let name_of = |what, name| named(given, what, name);
        // Requests of 4, 1 and 3 tokens, the second shorter than its history.
        let mut fed = vec![
            ("I", ty, int64(&[8], &[4, 9, 2, 6, 8, 5, 9, 1])),
            ("M", ty, multipliers),
            ("V", ty, vocabularies),
            ("C", INT32, int64(&[4], &[0, 4, 5, 8])),
            (name_of(Past, "P"), ty, int64(&[3, 2], &[9, 6, 1, 7, 2, 9])),
            (name_of(Offsets, "O"), ty, offsets),
            (name_of(End, "E"), ty, int64(&[], &[9])),
            (
                name_of(Segments, "S"),
                INT32,
                int64(&[8], &[0, 0, 1, 1, 2, 3, 3, 4]),
            ),
            (
                name_of(PastSegments, "Q"),
                INT32,
                int64(&[3, 2], &[0, 0, 1, 2, 5, 5]),
            ),
        ];
        let mut attrs = hash_attrs(given.contains(&Resets)).to_vec();
        if checked == 3 {
            // Past the capacity, past the end of the request, and within both.
            fed.push(("N", INT32, int64(&[3], &[9, 2, 1])));
            attrs.push(("state_update_capacity", i(3)));
        }
        add(
            &format!("VarlenNGramHashMapping{name}"),
            over_ids("VarlenNGramHashMapping", &fed, &attrs, checked),
        );
    }
}

fn murmurs(add: &mut impl FnMut(&str, Spec)) {
    let values = [0, 1, -1, 7_654_321, i64::from(i32::MIN), 65_536];
    let wide = [0, 1, -1, 7_654_321, i64::MIN, 1 << 40];
    for (name, ty, values, seed) in [
        ("", INT32, values, None),
        ("Seeded", INT32, values, Some(4_000_000_000)),
        ("Int64", INT64, wide, Some(42)),
    ] {
        let mut attrs = vec![("positive", i(0))];
        attrs.extend(seed.map(|s| ("seed", i(s))));
        add(
            &format!("MurmurHash3{name}"),
            over_ids(
                "MurmurHash3",
                &[("A", ty, int64(&[2, 3], &values))],
                &attrs,
                0,
            ),
        );
    }
    // "If value is 1, output type is uint32_t", as it is by default.
    let unsigned = |ty: i32| over_ids("MurmurHash3", &[("A", ty, int64(&[2, 3], &values))], &[], 0);
    add("MurmurHash3Unsigned", unsigned(INT32));
    add("MurmurHash3Uint32", unsigned(UINT32));
    let nodes = vec![
        node("com.microsoft.MurmurHash3", &["A"], &["R"], &[]),
        node("Cast", &["R"], &["Y"], &[to(INT64)]),
    ];
    add(
        "MurmurHash3Float",
        Spec::new(&[("A", float(&[2, 3]))], nodes)
            .out(INT64)
            .microsoft(),
    );
}

/// `RestorePadding` of 5 tokens in two sequences of 4, which the oracle writes
/// over zeros.
fn paddings(add: &mut impl FnMut(&str, Spec)) {
    let offsets = integers(INT32, &[2, 4], &[0, 1, 2, 4, 5, 3, 6, 7]);
    let one = node("com.microsoft.RestorePadding", &["A", "F"], &["Y"], &[]);
    let case = Spec::new(&[("A", float(&[5, 3]))], vec![one])
        .inits(&[("F", offsets)])
        .microsoft();
    let inits = [
        ("ZEROS", floats(&[8, 3], &[0.0; 24])),
        ("AT", int64(&[5, 1], &[0, 1, 2, 4, 5])),
        ("SHAPE", int64(&[3], &[2, 4, 3])),
    ];
    let nodes = [
        node("ScatterND", &["ZEROS", "AT", "WA"], &["S"], &[]),
        node("Reshape", &["S", "SHAPE"], &["M"], &[]),
    ];
    add(
        "RestorePadding",
        defined(case.clone(), false, &inits, &nodes),
    );
    add("RestorePaddingHalf", defined(case, true, &inits, &nodes));
}

/// `QEmbedLayerNormalization` of two sequences of three words.
fn quantized_embeddings(add: &mut impl FnMut(&str, Spec)) {
    let table = |rows: i64, seed: i64| {
        let values: Vec<i64> = (0..rows * 4).map(|k| (k * 87 + seed) % 256).collect();
        integers(UINT8, &[rows, 4], &values)
    };
    let row = |values: &[i64]| integers(UINT8, &[4], values);
    let all = ["J", "T", "ST", "ZT", "K"];
    let given = [("epsilon", f(1e-5))];
    // The last one's tables are so small that the epsilon decides the deviation.
    for (name, optional, checked, attrs, unit) in [
        ("", &[][..], 0, &given[..], 1.0),
        ("All", &all[..], 0, &given[..], 1.0),
        ("Mask", &all[..], 1, &given[..], 1.0),
        ("NoMask", &[], 1, &given[..], 1.0),
        ("DefaultEpsilon", &[], 0, &[], 1e-6),
    ] {
        let inits = [
            ("J", integers(INT32, &[2, 3], &[0, 1, 1, 0, 0, 1])),
            ("W", table(5, 13)),
            ("P", table(4, 101)),
            ("T", table(2, 57)),
            ("G", row(&[128, 200, 90, 255])),
            ("B", row(&[3, 140, 99, 120])),
            ("K", integers(INT32, &[2, 3], &[1, 1, 0, 1, 1, 1])),
            ("SW", scale(0.03 * unit)),
            ("SP", scale(0.02 * unit)),
            ("ST", scale(0.05 * unit)),
            ("SG", scale(0.01)),
            ("SB", scale(0.04)),
            ("ZW", byte(UINT8, 120)),
            ("ZP", byte(UINT8, 7)),
            ("ZT", byte(UINT8, 200)),
            ("ZG", byte(UINT8, 5)),
            ("ZB", byte(UINT8, 110)),
        ];
        let left_out = |n: &str| all.contains(&n) && !optional.contains(&n);
        let mut operands = vec!["I"];
        operands.extend(inits.iter().map(|(n, _)| if left_out(n) { "" } else { *n }));
        let held: Vec<(&str, T)> = inits
            .iter()
            .filter(|(n, _)| !left_out(n))
            .cloned()
            .collect();
        let mut outputs = ["L", "N"];
        outputs[checked] = "R";
        let nodes = vec![
            node("Cast", &["A"], &["I"], &[to(INT32)]),
            node(
                "com.microsoft.QEmbedLayerNormalization",
                &operands,
                &outputs,
                attrs,
            ),
            node("Cast", &["R"], &["Y"], &[to(FLOAT)]),
        ];
        let ids = int64(&[2, 3], &[4, 0, 2, 1, 1, 3]);
        add(
            &format!("QEmbedLayerNorm{name}"),
            Spec::new(&[("A", ids)], nodes).inits(&held).microsoft(),
        );
    }
}

/// `PackedSparseAttentionIndexerMerge`, which onnxruntime computes on CUDA
/// alone: the "stable union of a mapped base selection" and a range or a second
/// selection. "Status is 0 for success, 1 for invalid device metadata, or 2 for
/// capacity overflow; failures return count 0 and all -1."
fn merged_exact(c: &Spec, given: &Named) -> Values {
    let merge = c
        .nodes
        .iter()
        .find(|n| n.op.ends_with("IndexerMerge"))
        .expect("the case merges");
    let Some(&Attr::Int(most)) = merge.attr("max_output_entries") else {
        panic!("max_output_entries is an int")
    };
    let of = |name: &str| {
        let (t, elements) = operand(given, name);
        let width = *t.dims.last().expect("a selection has an axis");
        (usize::try_from(width).expect("an extent"), elements.ints())
    };
    let [(width, table), (rows, counts), (queries, mapped)] = ["A", "B", "C"].map(of);
    let [first, second] = if merge.inputs.len() == 5 {
        ["D", "E"]
    } else {
        ["F", "G"]
    }
    .map(of);
    let prefix = |row: usize, width: usize, table: &[i64], count: i64| {
        let count = usize::try_from(count).ok().filter(|n| *n <= width)?;
        let kept = &table[row * width..][..count];
        kept.iter().all(|v| *v >= 0).then(|| kept.to_vec())
    };
    let union = |query: usize| {
        let row = usize::try_from(mapped[query]).ok().filter(|r| *r < rows)?;
        let mut merged: Vec<i64> = Vec::new();
        let more = if merge.inputs.len() == 5 {
            let [start, end] = [first.1[query], second.1[query]];
            (0 <= start && start <= end).then(|| (start..end).collect())?
        } else {
            prefix(query, first.0, first.1, second.1[query])?
        };
        for v in prefix(row, width, table, counts[row])?
            .into_iter()
            .chain(more)
        {
            if !merged.contains(&v) {
                merged.push(v);
            }
        }
        Some(merged)
    };
    let checked = merge.outputs.iter().position(|o| o == "R");
    let mut data = Vec::new();
    for query in 0..queries {
        let merged = union(query);
        let (mut kept, status) = match merged {
            None => (Vec::new(), 1),
            Some(m) if m.len() as i64 > most => (Vec::new(), 2),
            Some(m) => (m, 0),
        };
        match checked {
            Some(0) => {
                kept.resize(usize::try_from(most).expect("a width"), -1);
                data.extend(kept);
            }
            Some(1) => data.push(kept.len() as i64),
            _ => data.push(status),
        }
    }
    let mut dims = vec![8];
    if checked == Some(0) {
        dims.push(most);
    }
    Values {
        dims,
        data: Elements::Int(data),
    }
}

fn merges(add: &mut impl FnMut(&str, Spec)) {
    // The third row holds a negative index in its prefix, and the fifth query
    // maps to a row that is not there. The sixth has more than fit.
    let base = [
        (
            "A",
            INT32,
            int64(&[3, 4], &[5, 3, 5, 9, 0, 2, -1, -1, 7, 8, 9, -3]),
        ),
        ("B", INT32, int64(&[3], &[4, 2, 4])),
        ("C", INT32, int64(&[8], &[0, 1, 1, 2, 5, 0, 1, 1])),
    ];
    let range = [
        ("D", INT32, int64(&[8], &[3, 1, 4, 0, 0, 0, 3, -1])),
        ("E", INT32, int64(&[8], &[6, 5, 4, 1, 1, 20, 2, 2])),
    ];
    let more = [
        9, 4, 4, 1, 2, 0, 6, -1, -1, 1, 1, 1, 1, 1, 1, 10, 11, 12, 1, 1, 1, 3, -2, 0,
    ];
    let indices = [
        ("", INT32, int64(&[0], &[])),
        ("", INT32, int64(&[0], &[])),
        ("F", INT32, int64(&[8, 3], &more)),
        ("G", INT32, int64(&[8], &[3, 3, 1, 3, 3, 3, 4, 2])),
    ];
    for (name, policy, after) in [
        ("Range", "append_range", &range[..]),
        ("Indices", "append_indices", &indices),
    ] {
        let attrs = [("max_output_entries", i(5)), ("policy_mode", s(policy))];
        for (output, checked) in [("", 0), ("Counts", 1), ("Status", 2)] {
            let fed = [&base[..], after].concat();
            let mut merge = over_ids("PackedSparseAttentionIndexerMerge", &fed, &attrs, checked);
            // None of the three outputs is optional.
            let node = &mut merge.nodes[fed.iter().filter(|(n, ..)| !n.is_empty()).count()];
            for at in checked + 1..3 {
                node.outputs.push(format!("R{at}"));
            }
            add(&format!("Merged{name}{output}"), merge.exact(merged_exact));
        }
    }
}
