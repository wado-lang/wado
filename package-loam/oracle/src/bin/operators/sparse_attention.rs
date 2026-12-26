//! The cases of the attention that reads only some of the keys before a query.
//! onnxruntime's CPU runs `SparseAttention` alone.

use loam_oracle::model::{Attr, INT32, node};

use super::definition::apart;
use super::{
    Oracle, Spec, T, dynamic_sparse_attention, f, i, int64, integers, named, sparse_indexer, turns,
};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    blocks(add);
    dynamic_sparse_attention::cases(add);
    sparse_indexer::cases(add);
}

fn int32(dims: &[i64], values: &[i64]) -> T {
    integers(INT32, dims, values)
}

/// The keys a cache holds: two blocks of 16.
const HELD: i64 = 32;

/// A `SparseAttention` of `tokens` after those that make `total`, for a batch
/// whose entries hold `lengths`, under one or two layouts of two blocks. In the
/// second, the second block reads itself alone.
struct Blocks<'a> {
    tokens: i64,
    total: i64,
    lengths: [i64; 2],
    layouts: i64,
    /// Of the queries, and of the keys.
    heads: [i64; 2],
    width: i64,
    /// Whether the query holds the key and the value too.
    merged: bool,
    rotary: bool,
    attrs: &'a [(&'a str, Attr)],
    /// Which of the three results the case checks.
    output: usize,
}

const PROMPT: Blocks = Blocks {
    tokens: 20,
    total: 20,
    lengths: [20, 20],
    layouts: 2,
    heads: [4, 2],
    width: 8,
    merged: false,
    rotary: false,
    attrs: &[],
    output: 0,
};

fn in_blocks(c: &Blocks) -> Spec {
    let [heads, groups] = c.heads;
    let rows = |heads: i64, from: usize| apart(&[2, c.tokens, heads * c.width], from);
    let held = |from: usize| apart(&[2, groups, HELD, c.width], from);
    let mut inputs = if c.merged {
        vec![("Q", rows(heads + 2 * groups, 0))]
    } else {
        vec![
            ("Q", rows(heads, 0)),
            ("K", rows(groups, 1)),
            ("V", rows(groups, 2)),
        ]
    };
    inputs.extend([("PK", held(3)), ("PV", held(4))]);
    let rows = 3 * c.layouts as usize;
    let mut inits = vec![
        ("R", int32(&[c.layouts, 3], &[0, 1, 3, 0, 1, 2][..rows])),
        ("C", int32(&[c.layouts, 3], &[0, 0, 1, 0, 1, -1][..rows])),
        ("T", int32(&[], &[c.total])),
        ("L", int32(&[2], &c.lengths)),
    ];
    let [k, v] = if c.merged { ["", ""] } else { ["K", "V"] };
    let mut operands = vec!["Q", k, v, "PK", "PV", "R", "C", "T", "L"];
    if c.rotary {
        inits.push(("COS", turns([HELD, c.width / 2], f64::cos)));
        inits.push(("SIN", turns([HELD, c.width / 2], f64::sin)));
        operands.extend(["COS", "SIN"]);
    }
    let mut attrs = vec![
        ("num_heads", i(heads)),
        ("kv_num_heads", i(groups)),
        ("sparse_block_size", i(16)),
        ("do_rotary", i(i64::from(c.rotary))),
    ];
    attrs.extend_from_slice(c.attrs);
    let mut outputs = ["O", "NK", "NV"];
    outputs[c.output] = "Y";
    let op = "com.microsoft.SparseAttention";
    let mut spec = Spec::new(&inputs, vec![node(op, &operands, &outputs, &attrs)])
        .inits(&inits)
        .microsoft();
    // onnxruntime's kernel takes no cache but one it writes in place.
    spec.oracle = Some(Oracle {
        in_place: vec![("PK", outputs[1]), ("PV", outputs[2])],
        ..Oracle::default()
    });
    spec
}

fn blocks(add: &mut impl FnMut(&str, Spec)) {
    add("SparseAttention", in_blocks(&PROMPT));
    let cached = Blocks {
        tokens: 3,
        total: 23,
        lengths: [23, 23],
        ..PROMPT
    };
    add("SparseAttentionCached", in_blocks(&cached));
    add(
        "SparseAttentionPresentKey",
        in_blocks(&Blocks {
            output: 1,
            width: 16,
            rotary: true,
            ..cached
        }),
    );
    add(
        "SparseAttentionPresentValue",
        in_blocks(&Blocks {
            output: 2,
            ..cached
        }),
    );
    add(
        "SparseAttentionRotary",
        in_blocks(&Blocks {
            width: 16,
            rotary: true,
            ..cached
        }),
    );
    add(
        "SparseAttentionPacked",
        in_blocks(&Blocks {
            merged: true,
            attrs: &[("scale", f(0.25))],
            ..cached
        }),
    );
    // Where an entry is shorter than the longest, onnxruntime masks its first
    // head alone: the others read the keys after a query.
    let padded = Blocks {
        lengths: [17, 20],
        layouts: 1,
        heads: [1, 1],
        ..PROMPT
    };
    // What a padding token computes is not defined, so the case leaves them out.
    let mut real = in_blocks(&padded);
    real.nodes[0].outputs[0] = "O".to_string();
    let bounds = ["O", "FROM", "TO", "ALONG"];
    real.nodes.push(node("Slice", &bounds, &["Y"], &[]));
    real.inits.extend(named(&[
        ("FROM", int64(&[1], &[0])),
        ("TO", int64(&[1], &[padded.lengths[0]])),
        ("ALONG", int64(&[1], &[1])),
    ]));
    add("SparseAttentionLengths", real);
    let next = Blocks {
        tokens: 1,
        total: 21,
        lengths: [18, 21],
        width: 16,
        rotary: true,
        attrs: &[("rotary_interleaved", i(1))],
        ..padded
    };
    add("SparseAttentionLengthsNext", in_blocks(&next));
    // Unturned: onnxruntime turns several tokens of the second entry by other
    // positions than the rows it writes them at.
    add(
        "SparseAttentionLengthsPresentKey",
        in_blocks(&Blocks {
            tokens: 3,
            total: 23,
            lengths: [18, 23],
            output: 1,
            ..padded
        }),
    );
}
