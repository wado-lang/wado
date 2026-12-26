//! The cases of `DynamicSparseAttention`, which no kernel of onnxruntime's CPU
//! computes, so a definition written from its documentation judges them.

use half::bf16;
use loam_oracle::model::{Attr, FLOAT, FLOAT16, INT8, INT32, Node};

use super::definition::{
    Given, apart, asked, defined_node, number, placed, read, rounded, scale_of, text, with,
};
use super::{Named, Reals, Spec, T, Values, f, floats, i, int64, integers, narrowed, s, turns};

const DYNAMIC: &str = "com.microsoft.DynamicSparseAttention";

/// The operands by the names the cases give them, in the operator's order.
const ORDER: [&str; 20] = [
    "Q", "K", "V", "PK", "PV", "AK", "AV", "I", "C", "L", "T", "COS", "SIN", "P", "QN", "KN", "S",
    "", "KS", "VS",
];

/// The heads of the queries and of the keys, the batch, the tokens and the
/// elements of a head.
const HEADS: [i64; 2] = [4, 2];
const BATCH: i64 = 2;
const TOKENS: i64 = 3;

/// One row for each head of each token of each batch entry: `[b][h][t]`.
type Rows = Vec<Vec<Vec<Vec<f64>>>>;

/// The definition's reading of the node of a case.
struct Dynamic<'a> {
    n: &'a Node,
    given: &'a Named,
    heads: usize,
    groups: usize,
    width: usize,
    batch: usize,
    steps: usize,
}

impl Dynamic<'_> {
    fn get(&self, name: &str) -> Option<Reals> {
        let at = ORDER.iter().position(|n| *n == name);
        read(
            self.n,
            self.given,
            at.expect("the operator has the operand"),
        )
    }

    fn switched(&self, attr: &str) -> bool {
        number(self.n, attr, 0.0) != 0.0
    }

    /// `count` heads of each token of `x`, `[batch, sequence, …]`, whose rows
    /// hold them from element `from` on.
    fn split(&self, x: &Reals, from: usize, count: usize) -> Rows {
        let row = x.dims[2] as usize;
        let one = |b: usize, h: usize, t: usize| {
            let start = (b * self.steps + t) * row + from + h * self.width;
            x.data[start..start + self.width].to_vec()
        };
        (0..self.batch)
            .map(|b| {
                (0..count)
                    .map(|h| (0..self.steps).map(|t| one(b, h, t)).collect())
                    .collect()
            })
            .collect()
    }

    /// The rows of `x`, "in BNSH layout".
    fn cached(&self, x: &Reals) -> Rows {
        let rows: Vec<Vec<f64>> = x.data.chunks(self.width).map(<[f64]>::to_vec).collect();
        let length = x.dims[2] as usize;
        let heads: Vec<_> = rows.chunks(length).map(<[_]>::to_vec).collect();
        heads.chunks(self.groups).map(<[_]>::to_vec).collect()
    }

    /// `rows` normalized by the weight operand `name` holds, where it is given.
    fn normalized(&self, rows: &mut Rows, name: &str) {
        let Some(weight) = self.get(name) else {
            return;
        };
        let epsilon = number(self.n, "qk_norm_epsilon", f64::NAN);
        for row in rows.iter_mut().flatten().flatten() {
            let square = row.iter().map(|v| v * v).sum::<f64>() / row.len() as f64;
            let by = (square + epsilon).sqrt();
            for (v, w) in row.iter_mut().zip(&weight.data) {
                *v = *v / by * w;
            }
        }
    }

    /// `rows` turned, each token by the row of the tables at its position.
    fn rotated(&self, rows: &mut Rows, first: &[usize]) {
        if !self.switched("do_rotary") {
            return;
        }
        let [cos, sin] = ["COS", "SIN"].map(|name| self.get(name).expect("a table is given"));
        let pairs = cos.dims[1] as usize;
        let from = number(self.n, "rotary_offset", 0.0) as usize;
        let places = self.get("P").map(|p| p.data);
        for (b, entry) in rows.iter_mut().enumerate() {
            for (t, row) in entry.iter_mut().flat_map(|h| h.iter_mut().enumerate()) {
                let place = match &places {
                    Some(places) => places[b * self.steps + t] as usize,
                    None => first[b] + t,
                };
                for p in 0..pairs {
                    let [x, y] = if self.switched("rotary_interleaved") {
                        [from + 2 * p, from + 2 * p + 1]
                    } else {
                        [from + p, from + pairs + p]
                    };
                    let [c, s] = [&cos, &sin].map(|table| table.data[place * pairs + p]);
                    [row[x], row[y]] = [c * row[x] - s * row[y], s * row[x] + c * row[y]];
                }
            }
        }
    }

    /// The cache operand `past` holds with `rows` written from the row `first` of
    /// each entry, as it is returned and as it is read. Rows no entry fills hold
    /// the newest, which the documentation leaves open.
    fn appended(&self, past: &str, rows: &Rows, first: &[usize]) -> [Rows; 2] {
        let scales = self.get(match past {
            "PK" => "KS",
            _ => "VS",
        });
        let total = self.get("T").expect("a total is given").data[0] as usize;
        let held = self.get(past);
        let length = held.as_ref().map_or(0, |held| held.dims[2] as usize);
        let capacity = length.max(total);
        let mut present = held.map_or_else(
            || vec![vec![Vec::new(); self.groups]; self.batch],
            |held| self.cached(&held),
        );
        let mut seen = present.clone();
        for (b, entry) in present.iter_mut().enumerate() {
            for (g, kept) in entry.iter_mut().enumerate() {
                let newest = rows[b][g][self.steps - 1].clone();
                kept.resize(capacity, newest);
                for (t, row) in rows[b][g].iter().enumerate() {
                    kept[first[b] + t].clone_from(row);
                }
                let scale = scales.as_ref().map(|s| &s.data[g * self.width..]);
                if let Some(scale) = scale {
                    for row in &mut kept[first[b]..first[b] + self.steps] {
                        for (v, s) in row.iter_mut().zip(scale) {
                            *v = (*v / s).round_ties_even().clamp(-128.0, 127.0);
                        }
                    }
                }
                seen[b][g].clone_from(kept);
                if let Some(scale) = scale {
                    for row in &mut seen[b][g] {
                        for (v, s) in row.iter_mut().zip(scale) {
                            *v *= s;
                        }
                    }
                }
            }
        }
        [present, seen]
    }

    /// What each head of each token reads of `main`, the keys and the values of
    /// the cache, which hold the first token of each entry at `first`, and of the
    /// auxiliary ones.
    fn output(&self, q: &Rows, main: [&Rows; 2], first: &[usize]) -> Vec<f64> {
        let auxiliary = self.get("AK").map(|k| self.cached(&k));
        let value = self.get("AV").map(|v| self.cached(&v));
        let value = value.or(auxiliary.clone());
        let is_local = text(self.n, "attention_mode", "") == "local_plus_selected";
        let window = number(self.n, "local_window_size", 0.0) as usize;
        let [selected, counts] =
            ["I", "C"].map(|name| self.get(name).expect("a selection is given"));
        let capacity = selected.dims[1] as usize;
        let sinks = self.get("S").map(|s| s.data);
        let scale = scale_of(self.n, self.width);
        let mut data = Vec::new();
        for row in 0..self.batch * self.steps {
            let [b, t] = [row / self.steps, row % self.steps];
            let chosen = &selected.data[row * capacity..][..counts.data[row] as usize];
            for (h, queries) in q[b].iter().enumerate() {
                let g = h / (self.heads / self.groups);
                let mut reads = Vec::new();
                let mut source = main;
                if is_local {
                    let end = first[b] + t + 1;
                    for j in end.saturating_sub(window)..end {
                        reads.push(source.map(|rows| &rows[b][g][j]));
                    }
                    source =
                        [&auxiliary, &value].map(|rows| rows.as_ref().expect("a source is given"));
                }
                for j in chosen {
                    reads.push(source.map(|rows| &rows[b][g][*j as usize]));
                }
                let sink = match &sinks {
                    Some(sinks) => Some(sinks[h]),
                    None => self.switched("smooth_softmax").then_some(0.0),
                };
                data.extend(attended(&queries[t], &reads, scale, sink));
            }
        }
        data
    }

    /// `rows`, "in BNSH layout".
    fn joined(&self, rows: &Rows) -> Reals {
        let dims = [self.batch, self.groups, rows[0][0].len(), self.width];
        Reals {
            dims: dims.map(|extent| extent as i64).to_vec(),
            data: rows.iter().flatten().flatten().flatten().copied().collect(),
        }
    }
}

/// The values of `read`, each a key and a value, that `q` reads, and `none`
/// where it reads nothing. A `sink` "contributes to the shared softmax
/// denominator but has no value vector".
fn attended(q: &[f64], read: &[[&Vec<f64>; 2]], scale: f64, sink: Option<f64>) -> Vec<f64> {
    let score = |k: &[f64]| (scale * q.iter().zip(k).map(|(q, k)| q * k).sum::<f64>()).exp();
    let weights: Vec<f64> = read.iter().map(|[k, _]| score(k)).collect();
    let sum = weights.iter().sum::<f64>() + sink.map_or(0.0, f64::exp);
    let mut y = vec![0.0; q.len()];
    for ([_, v], weight) in read.iter().zip(&weights) {
        for (y, v) in y.iter_mut().zip(*v) {
            *y += weight / sum * v;
        }
    }
    y
}

fn dynamic_exact(c: &Spec, given: &Named) -> Values {
    let (n, is_half) = defined_node(c, DYNAMIC);
    let [heads, groups] = ["num_heads", "kv_num_heads"].map(|a| number(n, a, 0.0) as usize);
    let query = read(n, given, 0).expect("a query is given");
    let is_packed = n.inputs[1].is_empty();
    let all = heads + if is_packed { 2 * groups } else { 0 };
    let d = Dynamic {
        n,
        given,
        heads,
        groups,
        width: query.dims[2] as usize / all,
        batch: query.dims[0] as usize,
        steps: query.dims[1] as usize,
    };
    let mut q = d.split(&query, 0, d.heads);
    let [mut k, v] = if is_packed {
        [heads, heads + groups].map(|from| d.split(&query, from * d.width, groups))
    } else {
        ["K", "V"].map(|name| d.split(&d.get(name).expect("a row is given"), 0, groups))
    };
    let lengths = d.get("L").expect("the lengths are given").data;
    let first: Vec<usize> = lengths
        .iter()
        .map(|last| (*last as usize + 1).saturating_sub(d.steps))
        .collect();
    d.normalized(&mut q, "QN");
    d.normalized(&mut k, "KN");
    d.rotated(&mut q, &first);
    d.rotated(&mut k, &first);
    let [present_key, keys] = d.appended("PK", &k, &first);
    let [present_value, values] = d.appended("PV", &v, &first);

    let data = d.output(&q, [&keys, &values], &first);
    let to_bf16 = d.switched("output_bf16");
    let held = |v: f64| {
        if to_bf16 {
            f64::from(bf16::from_f64(v))
        } else {
            rounded(v, is_half)
        }
    };
    let output = Reals {
        dims: vec![query.dims[0], query.dims[1], (heads * d.width) as i64],
        data: data.into_iter().map(held).collect(),
    };
    asked(
        n,
        given,
        vec![output, d.joined(&present_key), d.joined(&present_value)],
    )
}

fn int32(dims: &[i64], values: &[i64]) -> T {
    integers(INT32, dims, values)
}

/// The queries, the keys and the values of `TOKENS` tokens over heads of
/// `width`, after the cache that makes `total`, `[total, last…]` with the last
/// row of each batch entry.
fn tokens(width: i64, lengths: [i64; 3]) -> Given {
    let row = |heads: i64, from: usize| apart(&[BATCH, TOKENS, heads * width], from);
    let [total, a, b] = lengths;
    vec![
        ("Q", row(HEADS[0], 0)),
        ("K", row(HEADS[1], 1)),
        ("V", row(HEADS[1], 2)),
        ("L", int32(&[BATCH], &[a, b])),
        ("T", int32(&[], &[total])),
    ]
}

/// The keys and the values of a cache of `length`.
fn past(width: i64, length: i64) -> [(&'static str, T); 2] {
    let held = |from: usize| apart(&[BATCH, HEADS[1], length, width], from);
    [("PK", held(3)), ("PV", held(4))]
}

/// Up to 3 of the first 5 entries for each token, in no order. The second token
/// of the first batch entry reads none.
fn selection() -> [(&'static str, T); 2] {
    let rows = [
        [2, 0, -1],
        [-1, -1, -1],
        [4, 1, 3],
        [0, -1, -1],
        [3, 2, 0],
        [1, 4, -1],
    ];
    [
        ("I", int32(&[BATCH * TOKENS, 3], rows.as_flattened())),
        ("C", int32(&[BATCH * TOKENS], &[2, 0, 3, 1, 3, 2])),
    ]
}

/// `DynamicSparseAttention` of the operands `given`, whose output `at` is `Y`.
fn dynamic(given: &Given, at: usize, attrs: &[(&'static str, Attr)]) -> Spec {
    let mut all = vec![("num_heads", i(HEADS[0])), ("kv_num_heads", i(HEADS[1]))];
    let is_local = given.iter().any(|(name, _)| *name == "AK");
    let [mode, source] = if is_local {
        ["local_plus_selected", "auxiliary"]
    } else {
        ["selected_only", "main"]
    };
    all.extend([
        ("attention_mode", s(mode)),
        ("selected_kv_source", s(source)),
    ]);
    all.extend_from_slice(attrs);
    placed(DYNAMIC, &ORDER, given, [at, 1], &all).exact(dynamic_exact)
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let appended = with(tokens(4, [7, 6, 6]), &selection());
    let appended = with(appended, &past(4, 4));
    add("DynamicSparseAttention", dynamic(&appended, 0, &[]));
    add(
        "DynamicSparseAttentionPresentKey",
        dynamic(&appended, 1, &[]),
    );
    let to_bf16 = [("output_bf16", i(1)), ("scale", f(0.25))];
    for (name, attrs) in [("Half", &to_bf16[1..]), ("OutputBf16", &to_bf16[..])] {
        let held = ["Q", "K", "V", "PK", "PV"].map(|n| (n, FLOAT16));
        add(
            &format!("DynamicSparseAttention{name}"),
            narrowed(dynamic(&appended, 0, attrs), &held),
        );
    }

    // A buffer of 8 rows, of which the entries fill 5 and 7.
    let buffered = with(tokens(4, [7, 4, 6]), &selection());
    let buffered = with(buffered, &past(4, 8));
    let sink = ("S", apart(&[HEADS[0]], 5));
    let sunk = with(buffered.clone(), &[sink]);
    add("DynamicSparseAttentionBuffer", dynamic(&sunk, 0, &[]));
    add("DynamicSparseAttentionBufferValue", dynamic(&sunk, 2, &[]));

    let row = (HEADS[0] + 2 * HEADS[1]) * 4;
    let mut first = with(
        tokens(4, [3, 2, 2]),
        &[("Q", apart(&[BATCH, TOKENS, row], 0))],
    );
    first.retain(|(name, _)| !["K", "V"].contains(name));
    let early = int32(&[BATCH * TOKENS, 1], &[0, 1, 0, 0, 0, 2]);
    let ones = int32(&[BATCH * TOKENS], &[1; 6]);
    let first = with(first, &[("I", early), ("C", ones)]);
    let smooth = [("smooth_softmax", i(1))];
    add("DynamicSparseAttentionPacked", dynamic(&first, 0, &smooth));

    let auxiliary = |from: usize| apart(&[BATCH, HEADS[1], 5, 4], from);
    let local = with(buffered, &[("AK", auxiliary(6))]);
    let shared = [("local_window_size", i(2)), ("auxiliary_kv_shared", i(1))];
    add("DynamicSparseAttentionLocal", dynamic(&local, 0, &shared));
    let own = with(local, &[("AV", auxiliary(7))]);
    let wide = [("local_window_size", i(6)), smooth[0].clone()];
    add("DynamicSparseAttentionLocalValue", dynamic(&own, 0, &wide));
    turned(add);
    whole(add);
}

/// The queries and the keys normalized and turned.
fn turned(add: &mut impl FnMut(&str, Spec)) {
    let given = with(tokens(16, [7, 4, 6]), &selection());
    let given = with(given, &past(16, 8));
    let tables = [
        ("COS", turns([8, 4], f64::cos)),
        ("SIN", turns([8, 4], f64::sin)),
        ("QN", apart(&[16], 5)),
        ("KN", apart(&[16], 6)),
    ];
    let given = with(given, &tables);
    let attrs = [
        ("do_rotary", i(1)),
        ("rotary_offset", i(8)),
        ("qk_norm_epsilon", f(1e-6)),
        ("rotary_interleaved", i(1)),
    ];
    add(
        "DynamicSparseAttentionTurned",
        dynamic(&given, 0, &attrs[..3]),
    );
    add(
        "DynamicSparseAttentionTurnedKey",
        dynamic(&given, 1, &attrs),
    );
    let places = int64(&[BATCH, TOKENS], &[0, 5, 2, 7, 1, 1]);
    let placed = with(given, &[("P", places)]);
    add(
        "DynamicSparseAttentionPlaced",
        dynamic(&placed, 1, &attrs[..3]),
    );
}

/// A cache of int8, whose scales saturate a few of the new elements.
fn whole(add: &mut impl FnMut(&str, Spec)) {
    let held = |from: i64| {
        let count = BATCH * HEADS[1] * 8 * 4;
        let values: Vec<i64> = (0..count).map(|at| (at * 37 + from) % 256 - 128).collect();
        integers(INT8, &[BATCH, HEADS[1], 8, 4], &values)
    };
    let steps = |from: u32| {
        let count = u32::try_from(HEADS[1] * 4).expect("a small count");
        let values: Vec<f64> = (0..count).map(|at| f64::from(at + from) / 1024.0).collect();
        floats(&[HEADS[1] * 4], &values)
    };
    let given = with(tokens(4, [7, 4, 6]), &selection());
    let given = with(
        given,
        &[
            ("PK", held(0)),
            ("PV", held(5)),
            ("KS", steps(1)),
            ("VS", steps(2)),
        ],
    );
    add("DynamicSparseAttentionInt8", dynamic(&given, 0, &[]));
    for (name, at) in [("Key", 1), ("Value", 2)] {
        let case = narrowed(dynamic(&given, at, &[]), &[]);
        assert_eq!(case.out, FLOAT, "the result is cast back");
        add(&format!("DynamicSparseAttentionInt8{name}"), case);
    }
}
