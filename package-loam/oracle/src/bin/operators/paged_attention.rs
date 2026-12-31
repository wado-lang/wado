//! The cases of the attentions over a cache in blocks, which no kernel of
//! onnxruntime's CPU computes, so a definition written from their documentation
//! judges them.

use loam_oracle::model::{Attr, FLOAT16, INT8, Node, UINT8};

use super::definition::{
    Given, apart, asked, attended, defined_node, dot, number, placed, quantize, read,
    rms_normalized, rounded, scale_of, text, turn_pairs, with,
};
use super::{
    Named, Reals, Spec, T, Values, f, floats, i, int32, int64, integers, narrowed, s, turns,
};

const PAGED: &str = "com.microsoft.PagedAttention";
const SPARSE: &str = "com.microsoft.SparsePagedAttention";

/// The operands by the names the cases give them, in each operator's order.
const PAGED_ORDER: [&str; 23] = [
    "Q", "K", "V", "KC", "VC", "B", "N", "TB", "COS", "SIN", "M", "SK", "QN", "KN", "KS", "VS", "",
    "R", "RT", "G", "QS", "RS", "P",
];
const SPARSE_ORDER: [&str; 21] = [
    "Q", "K", "V", "KC", "VC", "B", "N", "TB", "M", "I", "C", "AK", "AV", "AL", "COS", "SIN", "SK",
    "QN", "KN", "KS", "VS",
];

/// The heads of the queries and of the keys.
const HEADS: [i64; 2] = [4, 2];
/// Where each request's tokens end after the ones before it. The second has
/// none.
const BOUNDS: [i64; 4] = [0, 2, 2, 5];
const PAST: [i64; 3] = [3, 4, 2];
const TOKENS: i64 = 5;
/// The blocks, and the slots of each.
const BLOCKS: [i64; 2] = [6, 4];
/// The blocks of each request, in the order of its tokens.
const TABLE: [i64; 6] = [2, 0, 5, -1, 1, 4];

/// One row for each head of each token.
type Rows = Vec<Vec<Vec<f64>>>;

/// `x`, `heads` rows of `width` for each of its leading elements.
fn split(x: &[f64], heads: usize, width: usize) -> Rows {
    x.chunks(heads * width)
        .map(|row| row.chunks(width).map(<[f64]>::to_vec).collect())
        .collect()
}

/// "x * min(1, threshold / (||x||_2 + 1e-6))", where a threshold "of 0 disables
/// it".
fn clip(row: &mut [f64], threshold: f64) {
    let share = threshold / (dot(row, row).sqrt() + 1e-6);
    if threshold > 0.0 && share < 1.0 {
        for v in row {
            *v *= share;
        }
    }
}

/// The definition's reading of the node of a case.
struct Definition<'a> {
    n: &'a Node,
    given: &'a Named,
    order: &'a [&'a str],
    groups: usize,
    /// Which request each token is of, and its place among that one's.
    places: Vec<(usize, usize)>,
    /// How many tokens of each request the cache holds after the run.
    totals: Vec<usize>,
}

impl Definition<'_> {
    fn get(&self, name: &str) -> Option<Reals> {
        read(
            self.n,
            self.given,
            self.order.iter().position(|o| *o == name)?,
        )
    }

    fn switched(&self, attr: &str) -> bool {
        number(self.n, attr, 0.0) != 0.0
    }

    /// The slot of the cache for the token `at` of a request.
    fn slot(&self, request: usize, at: usize) -> Option<usize> {
        let table = self.get("TB").expect("a block table is given");
        let pages = table.dims[1] as usize;
        let page = at / BLOCKS[1] as usize;
        let block = (page < pages).then(|| table.data[request * pages + page])?;
        let is_mapped = (0..BLOCKS[0]).contains(&(block as i64));
        is_mapped.then_some((block as usize * BLOCKS[1] as usize) + at % BLOCKS[1] as usize)
    }

    /// `rows` normalized by the weight operand `name` holds, and turned.
    fn turned(&self, rows: &mut Rows, name: &str) {
        let epsilon = number(self.n, "qk_norm_epsilon", 1e-6);
        if let Some(weight) = self.get(name) {
            for row in rows.iter_mut().flatten() {
                *row = rms_normalized(row, &weight.data, epsilon);
            }
        }
        if !self.switched("do_rotary") {
            return;
        }
        let [cos, sin] = ["COS", "SIN"].map(|name| self.get(name).expect("a table is given"));
        let from = number(self.n, "rotary_offset", 0.0) as usize;
        for (heads, (_, place)) in rows.iter_mut().zip(&self.places) {
            for row in heads {
                let is_interleaved = self.switched("rotary_interleaved");
                turn_pairs(row, [&cos, &sin], *place, from, is_interleaved);
            }
        }
    }

    /// `rows` times the scales operand `name` holds for each head and channel,
    /// clipped by the attribute `limit`, and warmed.
    fn scaled(&self, rows: &mut Rows, name: &str, limit: &str) {
        let scales = self.get(name);
        let threshold = number(self.n, limit, 0.0);
        let alpha = number(self.n, "log_scale_alpha", 0.0);
        let floor = number(self.n, "log_scale_floor", 0.0);
        let places = self.get("P");
        for (t, heads) in rows.iter_mut().enumerate() {
            let tau = places.as_ref().filter(|_| alpha > 0.0).map_or(1.0, |p| {
                1.0 + alpha * ((p.data[t] + 1.0) / floor).max(1.0).ln()
            });
            for (h, row) in heads.iter_mut().enumerate() {
                if let Some(scales) = &scales {
                    let own = &scales.data[h * row.len()..];
                    for (v, s) in row.iter_mut().zip(own) {
                        *v *= s;
                    }
                }
                clip(row, threshold);
                for v in row {
                    *v *= tau;
                }
            }
        }
    }

    /// The cache operand `name` holds, with `rows` in the slot of each token, as
    /// it is returned and as it is read. An int4 is one half of a byte, the lower
    /// one first.
    fn stored(&self, name: &str, rows: &Rows) -> [Rows; 2] {
        let mut cache = self.get(name).expect("a cache is given");
        let mut width = cache.dims[3] as usize;
        let own_type = if name == "KC" { "k" } else { "v" };
        let is_packed = text(self.n, &format!("{own_type}_cache_dtype"), "") == "int4";
        if is_packed {
            width *= 2;
            let halves = |v: &f64| [v % 16.0, (v / 16.0).floor()];
            let signed = |v: f64| if v < 8.0 { v } else { v - 16.0 };
            cache.data = cache.data.iter().flat_map(halves).map(signed).collect();
        }
        let mut present = split(&cache.data, self.groups, width);
        let own = self.get("M").map(|m| m.data);
        let steps = self.get(if name == "KC" { "KS" } else { "VS" }).map(|s| {
            if s.data.len() == 1 {
                vec![s.data[0]; self.groups * width]
            } else {
                s.data
            }
        });
        for (t, (request, place)) in self.places.iter().enumerate() {
            let slot = match &own {
                Some(own) => usize::try_from(own[t] as i64).ok(),
                None => self.slot(*request, *place),
            };
            let Some(slot) = slot else { continue };
            for (g, row) in rows[t].iter().enumerate() {
                present[slot][g] = row.iter().map(|v| rounded(*v, true)).collect();
                if let Some(steps) = &steps {
                    present[slot][g].clone_from(row);
                    let limit = if is_packed { 8.0 } else { 128.0 };
                    quantize(&mut present[slot][g], &steps[g * width..], limit);
                }
            }
        }
        let mut seen = present.clone();
        if let Some(steps) = &steps {
            for heads in &mut seen {
                for (v, s) in heads.iter_mut().flatten().zip(steps) {
                    *v *= s;
                }
            }
        }
        if is_packed {
            let byte = |pair: &[f64]| pair[0].rem_euclid(16.0) + 16.0 * pair[1].rem_euclid(16.0);
            for row in present.iter_mut().flatten() {
                *row = row.chunks(2).map(byte).collect();
            }
        }
        [present, seen]
    }

    /// The places of its request that token `t` may read of the cache.
    fn visible(&self, t: usize, window: i64) -> Vec<usize> {
        let (request, place) = self.places[t];
        let is_causal = number(self.n, "is_causal", 1.0) != 0.0;
        let end = if is_causal {
            place + 1
        } else {
            self.totals[request]
        };
        (0..end)
            .filter(|j| window < 1 || *j as i64 > place as i64 - window)
            .filter(|j| self.slot(request, *j).is_some())
            .collect()
    }

    /// The score operand `R` adds for each head of token `t` at the distance
    /// `back`.
    fn by_distance(&self, relative: Option<&Rows>, t: usize, h: usize, back: i64) -> f64 {
        let Some(rows) = relative else { return 0.0 };
        let table = self.get("RT").expect("a table is given");
        let extent = table.dims[1];
        if back < 0 || back >= extent {
            return 0.0;
        }
        let column = |d: usize| table.data[d * extent as usize + back as usize];
        rows[t][h]
            .iter()
            .enumerate()
            .map(|(d, r)| r * column(d))
            .sum()
    }

    /// What each token of each head of `q` reads of `keys` and `values`, the
    /// slots of the cache.
    fn output(&self, q: &Rows, [keys, values]: [&Rows; 2], relative: Option<&Rows>) -> Vec<f64> {
        let scale = scale_of(self.n, q[0][0].len());
        let cap = number(self.n, "softcap", 0.0);
        let window = number(self.n, "local_window_size", -1.0) as i64;
        let sinks = self.get("SK");
        let chosen = ["I", "C"].map(|name| self.get(name));
        let filled = self.get("AL");
        let is_beside = text(self.n, "attention_mode", "") != "selected_only";
        let width = values[0][0].len();
        let mut data = Vec::new();
        for (t, heads) in q.iter().enumerate() {
            let (request, place) = self.places[t];
            let selected: Vec<usize> = match &chosen {
                [Some(rows), Some(counts)] => {
                    let row = rows.dims[1] as usize;
                    let own = &rows.data[t * row..][..counts.data[t] as usize];
                    let most = filled.as_ref().map_or(f64::INFINITY, |f| f.data[request]);
                    let held = own.iter().filter(|j| **j < most);
                    held.map(|j| *j as usize).collect()
                }
                _ => Vec::new(),
            };
            let mut main = self.visible(t, if is_beside { window } else { -1 });
            if !is_beside {
                main.retain(|j| selected.contains(j));
            }
            for (h, query) in heads.iter().enumerate() {
                let g = h / (heads.len() / self.groups);
                let score = |k: &[f64]| {
                    let score = scale * dot(query, k);
                    if cap > 0.0 {
                        cap * (score / cap).tanh()
                    } else {
                        score
                    }
                };
                let mut reads: Vec<(f64, Vec<f64>)> = Vec::new();
                for j in &main {
                    let slot = self.slot(request, *j).expect("a visible place has a slot");
                    let back = place as i64 - *j as i64;
                    let more = self.by_distance(relative, t, h, back);
                    reads.push((score(&keys[slot][g]) + more, values[slot][g].clone()));
                }
                if let Some(key) = self.get("AK").filter(|_| is_beside) {
                    let value = self
                        .get("AV")
                        .unwrap_or_else(|| self.get("AK").expect("a key"));
                    let [slots, own] = [key.dims[1], key.dims[2]].map(|extent| extent as usize);
                    let [key, value] = [key, value].map(|x| split(&x.data, own, query.len()));
                    for j in &selected {
                        let at = request * slots + j;
                        let [k, v] = [&key, &value].map(|rows| &rows[at][g.min(own - 1)]);
                        reads.push((score(k), v.clone()));
                    }
                }
                let sink = sinks.as_ref().map(|s| match s.dims.len() {
                    1 => s.data[h],
                    _ => s.data[t * heads.len() + h],
                });
                data.extend(attended(&reads, sink, width));
            }
        }
        if let Some(gate) = self.get("G") {
            for (v, g) in data.iter_mut().zip(gate.data) {
                *v /= 1.0 + (-g).exp();
            }
        }
        data
    }
}

/// The heads of the queries, the keys and the values of the case.
fn projected(d: &Definition, heads: usize, is_latent: bool) -> [Rows; 3] {
    let query = d.get("Q").expect("a query is given");
    let tokens = query.dims[0] as usize;
    let row = query.dims[1] as usize;
    let Some(key) = d.get("K") else {
        let width = row / (heads + 2 * d.groups);
        let every = split(&query.data, heads + 2 * d.groups, width);
        let part = |from: usize, count: usize| -> Rows {
            every
                .iter()
                .map(|rows| rows[from..from + count].to_vec())
                .collect()
        };
        return [
            part(0, heads),
            part(heads, d.groups),
            part(heads + d.groups, d.groups),
        ];
    };
    let width = row / heads;
    let q = split(&query.data, heads, width);
    let own = key.data.len() / tokens / width;
    let k = split(&key.data, own, width);
    let v = match d.get("V") {
        Some(value) => split(&value.data, d.groups, width),
        None if is_latent => Vec::new(),
        None => k.iter().map(|rows| rows[d.groups..].to_vec()).collect(),
    };
    let k = k.iter().map(|rows| rows[..d.groups].to_vec()).collect();
    [q, k, v]
}

fn paged_exact(c: &Spec, given: &Named) -> Values {
    let is_sparse = c.nodes.iter().any(|n| n.op == SPARSE);
    let (op, order) = if is_sparse {
        (SPARSE, &SPARSE_ORDER[..])
    } else {
        (PAGED, &PAGED_ORDER[..])
    };
    let (n, is_half) = defined_node(c, op);
    let [heads, groups] = ["num_heads", "kv_num_heads"].map(|a| number(n, a, 0.0) as usize);
    let mut d = Definition {
        n,
        given,
        order,
        groups,
        places: Vec::new(),
        totals: Vec::new(),
    };
    let [bounds, past] = ["B", "N"].map(|name| d.get(name).expect("the lengths are given").data);
    for (r, held) in past.iter().enumerate() {
        let count = (bounds[r + 1] - bounds[r]) as usize;
        let held = *held as usize;
        d.places.extend((0..count).map(|t| (r, held + t)));
        d.totals.push(held + count);
    }
    let is_latent = text(n, "kv_cache_layout", "SEPARATE") == "LATENT";
    let [mut q, mut k, mut v] = projected(&d, heads, is_latent);
    let width = q[0][0].len();
    let relative = d.get("R").map(|r| {
        let own = r.dims[1] as usize / heads;
        let mut rows = split(&r.data, heads, own);
        d.scaled(&mut rows, "RS", "rel_clip");
        d.scaled(&mut q, "QS", "qk_clip");
        for row in k.iter_mut().flatten() {
            clip(row, number(n, "qk_clip", 0.0));
        }
        if d.switched("v_rms_norm") {
            let epsilon = number(n, "v_rms_norm_epsilon", 1e-6);
            for row in v.iter_mut().flatten() {
                *row = rms_normalized(row, &vec![1.0; width], epsilon);
            }
        }
        rows
    });
    d.turned(&mut q, "QN");
    d.turned(&mut k, "KN");
    let [present_key, keys] = d.stored("KC", &k);
    let [present_value, values] = if is_latent {
        let kept = number(n, "v_head_size", width as f64) as usize;
        let one = |rows: &Vec<Vec<f64>>| vec![rows[0][..kept].to_vec()];
        [Vec::new(), keys.iter().map(one).collect()]
    } else {
        d.stored("VC", &v)
    };
    let data = d.output(&q, [&keys, &values], relative.as_ref());
    let output = Reals {
        dims: vec![q.len() as i64, (data.len() / q.len()) as i64],
        data: data.into_iter().map(|v| rounded(v, is_half)).collect(),
    };
    let cache = |rows: &Rows| {
        let data: Vec<f64> = rows.iter().flatten().flatten().copied().collect();
        let slots = BLOCKS[0] * BLOCKS[1] * groups as i64;
        Reals {
            dims: vec![
                BLOCKS[0],
                BLOCKS[1],
                groups as i64,
                data.len() as i64 / slots,
            ],
            data,
        }
    };
    asked(
        n,
        given,
        vec![output, cache(&present_key), cache(&present_value)],
    )
}

/// The operands of `TOKENS` tokens over heads of `width`.
fn tokens(width: i64) -> Given {
    let row = |heads: i64, from: usize| apart(&[TOKENS, heads * width], from);
    let cache = |from: usize| apart(&[BLOCKS[0], BLOCKS[1], HEADS[1], width], from);
    vec![
        ("Q", row(HEADS[0], 0)),
        ("K", row(HEADS[1], 1)),
        ("V", row(HEADS[1], 2)),
        ("KC", cache(3)),
        ("VC", cache(4)),
        ("B", int32(&[4], &BOUNDS)),
        ("N", int32(&[3], &PAST)),
        ("TB", int32(&[3, 2], &TABLE)),
    ]
}

/// `op` of the operands `given`, all that are halves held in them, whose output
/// `at` is `Y`.
fn paged(op: &str, given: &Given, at: usize, attrs: &[(&'static str, Attr)]) -> Spec {
    let order = if op == PAGED {
        &PAGED_ORDER[..]
    } else {
        &SPARSE_ORDER[..]
    };
    let is_given = |name: &str| given.iter().any(|(n, _)| *n == name);
    let named = |name: &str| attrs.iter().any(|(n, _)| *n == name);
    let mut all = vec![("num_heads", i(HEADS[0]))];
    if !named("kv_num_heads") {
        all.push(("kv_num_heads", i(HEADS[1])));
    }
    all.extend_from_slice(attrs);
    let outputs = if is_given("VC") { 3 } else { 2 };
    let case = placed(op, order, given, [at, outputs], &all).exact(paged_exact);
    let halves = [
        "Q", "K", "V", "KC", "VC", "COS", "SIN", "SK", "QN", "KN", "R", "G", "AK", "AV",
    ];
    let held: Vec<(&str, i32)> = given
        .iter()
        .filter(|(name, t)| halves.contains(name) && ![INT8, UINT8].contains(&t.ty))
        .map(|(name, _)| (*name, FLOAT16))
        .collect();
    narrowed(case, &held)
}

/// The operands that normalize the queries and the keys of heads of 16, and turn
/// their last 8 elements.
fn turning() -> [(&'static str, T); 4] {
    [
        ("COS", turns([8, 4], f64::cos)),
        ("SIN", turns([8, 4], f64::sin)),
        ("QN", apart(&[16], 5)),
        ("KN", apart(&[16], 6)),
    ]
}

/// Caches of int8, the keys with a scale for each channel and the values with
/// one for all, some of whose new elements saturate.
fn whole() -> [(&'static str, T); 4] {
    coded(INT8)
}

/// `whole`, or the same of int4 in a uint8.
fn coded(ty: i32) -> [(&'static str, T); 4] {
    let (width, least, unit) = if ty == UINT8 {
        (2, 0, 64.0)
    } else {
        (4, -128, 1024.0)
    };
    let dims = [BLOCKS[0], BLOCKS[1], HEADS[1], width];
    let held = |from: i64| {
        let bytes = 0..dims.iter().product();
        let values: Vec<i64> = bytes.map(|at| (at * 37 + from) % 256 + least).collect();
        integers(ty, &dims, &values)
    };
    let steps: Vec<f64> = (1..=8).map(|at| f64::from(at) / unit).collect();
    [
        ("KC", held(0)),
        ("VC", held(5)),
        ("KS", floats(&[HEADS[1], 1, 4], &steps)),
        ("VS", floats(&[1], &[8.0 / unit])),
    ]
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let given = tokens(4);
    let mut paged_as = |name: &str, given: &Given, at: usize, attrs: &[(&'static str, Attr)]| {
        add(
            &format!("PagedAttention{name}"),
            paged(PAGED, given, at, attrs),
        );
    };
    paged_as("", &given, 0, &[]);
    paged_as("PresentKey", &given, 1, &[]);
    paged_as("PresentValue", &given, 2, &[]);
    let windowed = [
        ("local_window_size", i(2)),
        ("softcap", f(0.5)),
        ("scale", f(0.75)),
    ];
    paged_as("Window", &given, 0, &windowed);
    let both = [("is_causal", i(0)), windowed[0].clone()];
    paged_as("BothWays", &given, 0, &both);

    // The second token is past the pages of its request, and the last request
    // has none.
    let table = int32(&[3, 1], &[2, 5, -1]);
    let unmapped = with(given.clone(), &[("TB", table)]);
    paged_as("Unmapped", &unmapped, 0, &[]);
    paged_as("UnmappedPresentKey", &unmapped, 1, &[]);
    // The second token is stored nowhere, and the fourth where no request reads.
    let mapped = with(
        given.clone(),
        &[("M", int32(&[TOKENS], &[11, -1, 6, 13, 16]))],
    );
    paged_as("SlotMapping", &mapped, 0, &[]);
    paged_as("SlotMappingPresentKey", &mapped, 1, &[]);
    let sunk = with(given.clone(), &[("SK", apart(&[HEADS[0]], 5))]);
    paged_as("Sink", &sunk, 0, &[]);

    let row = (HEADS[0] + 2 * HEADS[1]) * 4;
    let mut joined = with(given.clone(), &[("Q", apart(&[TOKENS, row], 0))]);
    joined.retain(|(name, _)| !["K", "V"].contains(name));
    paged_as("Packed", &joined, 0, &[]);

    let turned = with(tokens(16), &turning());
    let turn = [
        ("do_rotary", i(1)),
        ("rotary_offset", i(8)),
        ("rotary_interleaved", i(1)),
    ];
    paged_as("Turned", &turned, 0, &turn[..2]);
    paged_as("TurnedPresentKey", &turned, 1, &turn);

    let int8 = with(given.clone(), &whole());
    let quantized = [
        ("k_quant_type", s("PER_CHANNEL")),
        ("v_quant_type", s("PER_TENSOR")),
    ];
    paged_as("Int8", &int8, 0, &quantized);
    paged_as("Int8PresentKey", &int8, 1, &quantized);
    paged_as("Int8PresentValue", &int8, 2, &quantized);
    let int4 = with(given, &coded(UINT8));
    let logical = [("k_cache_dtype", s("int4")), ("v_cache_dtype", s("int4"))];
    let packed = [&quantized[..], &logical].concat();
    paged_as("Int4", &int4, 0, &packed);
    paged_as("Int4PresentKey", &int4, 1, &packed);
    paged_as("Int4PresentValue", &int4, 2, &packed);

    let mut latent = tokens(8);
    latent.retain(|(name, _)| !["V", "VC"].contains(name));
    let one = [
        ("K", apart(&[TOKENS, 8], 1)),
        ("KC", apart(&[BLOCKS[0], BLOCKS[1], 1, 8], 3)),
    ];
    let latent = with(latent, &one);
    let layout = [("kv_cache_layout", s("LATENT")), ("kv_num_heads", i(1))];
    paged_as("Latent", &latent, 0, &layout);
    let narrow = [&layout[..], &[("v_head_size", i(6)), ("scale", f(0.5))]].concat();
    paged_as("LatentValueWidth", &latent, 0, &narrow);
    paged_as("LatentPresentKey", &latent, 1, &layout);
    relative(&mut paged_as);
    sparse(add);
}

/// Attention by relative positions, over 3 distances.
fn relative(add: &mut impl FnMut(&str, &Given, usize, &[(&'static str, Attr)])) {
    let given = with(
        tokens(4),
        &[
            ("R", apart(&[TOKENS, HEADS[0] * 2], 7)),
            ("RT", apart(&[2, 3], 8)),
        ],
    );
    add("Relative", &given, 0, &[]);
    let more = [
        ("G", apart(&[TOKENS, HEADS[0] * 4], 9)),
        ("QS", apart(&[HEADS[0], 4], 10)),
        ("RS", apart(&[HEADS[0], 2], 11)),
        ("P", int64(&[TOKENS], &[3, 4, 2, 3, 4])),
        ("SK", apart(&[TOKENS, HEADS[0]], 12)),
        ("K", apart(&[TOKENS, 2 * HEADS[1] * 4], 1)),
    ];
    let mut every = with(given, &more);
    every.retain(|(name, _)| *name != "V");
    let attrs = [
        ("qk_clip", f(0.125)),
        ("rel_clip", f(0.0625)),
        ("log_scale_alpha", f(2.0)),
        ("log_scale_floor", f(3.5)),
        ("v_rms_norm", i(1)),
    ];
    add("RelativeScaled", &every, 0, &attrs);
    add("RelativeScaledPresentKey", &every, 1, &attrs);
    add("RelativeScaledPresentValue", &every, 2, &attrs);
}

/// `SparsePagedAttention` of up to 3 entries for each token.
fn sparse(add: &mut impl FnMut(&str, Spec)) {
    let mut sparse_as = |name: &str, given: &Given, at: usize, attrs: &[(&'static str, Attr)]| {
        add(
            &format!("SparsePagedAttention{name}"),
            paged(SPARSE, given, at, attrs),
        );
    };
    let main = [
        ("attention_mode", s("selected_only")),
        ("selected_kv_source", s("main")),
    ];
    let beside = [
        ("attention_mode", s("local_plus_selected")),
        ("selected_kv_source", s("auxiliary")),
    ];
    // The third token reads none, and the fourth is given one that follows it.
    let entries = [2, 0, -1, 4, 1, 3, -1, -1, -1, 1, 4, -1, 0, 2, 3];
    let selection = [
        ("I", int32(&[TOKENS, 3], &entries)),
        ("C", int32(&[TOKENS], &[2, 3, 0, 2, 3])),
    ];
    let given = with(tokens(4), &selection);
    let capped = [&main[..], &[("softcap", f(0.5))]].concat();
    sparse_as("", &given, 0, &main);
    sparse_as("PresentValue", &given, 2, &main);
    sparse_as("Softcap", &given, 0, &capped);
    let sunk = with(given.clone(), &[("SK", apart(&[HEADS[0]], 5))]);
    let every = [&main[..], &[("is_causal", i(0))]].concat();
    sparse_as("BothWays", &sunk, 0, &every);
    // "values below -1 or greater than or equal to num_blocks" are of no page.
    let table = int32(&[3, 2], &[2, 9, 5, -1, -2, 4]);
    let unmapped = with(given.clone(), &[("TB", table)]);
    sparse_as("Unmapped", &unmapped, 0, &every);

    let auxiliary = |heads: i64, from: usize| apart(&[3, 5, heads, 4], from);
    let apart_too = with(
        given.clone(),
        &[
            ("AK", auxiliary(HEADS[1], 6)),
            ("AV", auxiliary(HEADS[1], 7)),
            // The second token is given an entry past the ones its request has.
            ("AL", int32(&[3], &[4, 0, 5])),
        ],
    );
    sparse_as("Auxiliary", &apart_too, 0, &beside);
    let mut shared = with(apart_too, &[("AK", auxiliary(1, 6))]);
    shared.retain(|(name, _)| *name != "AV");
    let window = [("local_window_size", i(2)), ("auxiliary_kv_shared", i(1))];
    let window = [&beside[..], &window].concat();
    sparse_as("SharedAuxiliary", &shared, 0, &window);

    let mapped = [("M", int32(&[TOKENS], &[11, -1, 6, 13, 16]))];
    let int8 = with(with(given, &whole()), &mapped);
    let quantized = [
        &main[..],
        &[
            ("k_quant_type", s("PER_CHANNEL")),
            ("v_quant_type", s("PER_TENSOR")),
        ],
    ]
    .concat();
    sparse_as("Int8", &int8, 0, &quantized);
    let turned = with(with(tokens(16), &selection), &turning());
    let turn = [&main[..], &[("do_rotary", i(1)), ("rotary_offset", i(8))]].concat();
    sparse_as("Turned", &turned, 0, &turn);
    sparse_as("TurnedPresentKey", &turned, 1, &turn);
}
