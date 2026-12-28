//! The cases of `PackedSparseAttentionIndexer`, which no kernel of
//! onnxruntime's CPU computes, so a definition written from its documentation
//! judges them.

use loam_oracle::model::{Attr, FLOAT16};

use super::definition::{
    Given, apart, asked, defined_node, dot, number, placed, read, rms_normalized, rounded, with,
};
use super::sparse_indexer::turned;
use super::{Named, Reals, Spec, Values, i, int32, narrowed, s};

const INDEXER: &str = "com.microsoft.PackedSparseAttentionIndexer";

/// The heads of a query and the elements of each.
const HEADS: usize = 2;
const WIDTH: usize = 4;
/// Where each request's tokens end after the ones before it. The second has
/// none.
const BOUNDS: [i64; 4] = [0, 2, 2, 6];
const TOKENS: i64 = 6;

/// What the definition gives for the requests of a case.
#[derive(Default)]
struct Run {
    selected: Vec<f64>,
    counts: Vec<f64>,
    keys: Vec<f64>,
    buffer: Vec<f64>,
    lengths: Vec<f64>,
    captured: Vec<f64>,
    status: Vec<f64>,
}

/// The tokens of the `kept` blocks of `ratio` whose `keys` score highest with
/// the `heads` of a query, which any scale above 0 leaves in one order.
fn selection(heads: &[Vec<f64>], keys: &[Vec<f64>], ratio: usize, kept: usize) -> Vec<f64> {
    let score = |k: &Vec<f64>| heads.iter().map(|q| dot(q, k).max(0.0)).sum::<f64>();
    let mut scored: Vec<(f64, usize)> = keys.iter().map(score).zip(0..).collect();
    // Stable, so the earlier of two that tie stays first.
    scored.sort_by(|(a, _), (b, _)| b.total_cmp(a));
    let blocks = scored.iter().take(kept);
    let tokens = blocks.flat_map(|(_, block)| block * ratio..(block + 1) * ratio);
    tokens.map(|j| j as f64).collect()
}

/// The rows `x` holds of request `r`.
fn rows(x: &Reals, r: usize) -> Vec<Vec<f64>> {
    let count = x.dims[1] as usize;
    let own = &x.data[r * count * WIDTH..][..count * WIDTH];
    own.chunks(WIDTH).map(<[f64]>::to_vec).collect()
}

/// Whether each token is of one request.
fn covers(bounds: &[i64]) -> bool {
    // "cumulative_sequence_lengths[0] must be 0 and
    // cumulative_sequence_lengths[batch_size] must equal total_tokens".
    bounds.is_sorted() && bounds.first() == Some(&0) && bounds.last() == Some(&TOKENS)
}

/// The status of a request that says it holds `own` complete blocks and tokens
/// after them, `past` tokens in all, and is given `added` more, and `own` within
/// what a state holds.
fn judged(own: [i64; 2], past: i64, added: i64, [ratio, capacity]: [i64; 2]) -> (i64, [i64; 2]) {
    let clamped = [own[0].clamp(0, capacity), own[1].clamp(0, ratio - 1)];
    let [entries, rest] = own;
    let status = if own != clamped || past != entries * ratio + rest {
        1
    } else {
        2 * i64::from(entries + (rest + added) / ratio > capacity)
    };
    (status, clamped)
}

fn whole(x: &Reals) -> Vec<i64> {
    x.data.iter().map(|v| *v as i64).collect()
}

fn packed_exact(c: &Spec, given: &Named) -> Values {
    let (n, is_half) = defined_node(c, INDEXER);
    let get = |at: usize| read(n, given, at).expect("the operand is given");
    let [query, query_weight, key_weight, bounds] = [0, 2, 3, 6].map(get);
    let [past, state, buffer, lengths] = [7, 12, 13, 15].map(get);
    let waves = [4, 5].map(get);
    let row = query.dims[1] as usize;
    let own_key = read(n, given, 1);
    let new_key = |t: usize| match &own_key {
        Some(key) => key.data[t * WIDTH..][..WIDTH].to_vec(),
        None => query.data[t * row..][HEADS * WIDTH..row].to_vec(),
    };
    let [ratio, budget, capacity, most] = [
        "compress_ratio",
        "token_budget",
        "state_capacity",
        "state_update_capacity",
    ]
    .map(|name| number(n, name, 0.0) as usize);
    let epsilon = number(n, "epsilon", 1e-6);
    let captures = read(n, given, 16);
    let is_active = read(n, given, 17).is_none_or(|a| a.data[0] != 0.0);
    let line = budget + ratio - 1;
    let mut run = Run {
        selected: vec![-1.0; TOKENS as usize * line],
        counts: vec![0.0; TOKENS as usize],
        ..Run::default()
    };
    let [bounds, pasts, lengths] = [&bounds, &past, &lengths].map(whole);
    for r in 0..pasts.len() {
        let own = [lengths[2 * r], lengths[2 * r + 1]];
        let added = bounds[r + 1] - bounds[r];
        let (status, clamped) = judged(own, pasts[r], added, [ratio, capacity].map(|v| v as i64));
        let status = if covers(&bounds) { status } else { 1 };
        let mut keys = rows(&state, r);
        let mut held = rows(&buffer, r);
        run.status.push(status as f64);
        let mut captured = vec![0.0; most * WIDTH];
        if status != 0 {
            run.lengths.extend(clamped.map(|v| v as f64));
        } else {
            let [start, end] = [bounds[r], bounds[r + 1]].map(|at| at as usize);
            let [entries, rest] = clamped.map(|v| v as usize);
            let mut closed = entries;
            let mut pending = held[..rest].to_vec();
            for t in start..end {
                let place = pasts[r] as usize + t - start;
                pending.push(new_key(t));
                let mut stored = new_key(t);
                if pending.len() == ratio {
                    let mean = |e: usize| pending.iter().map(|k| k[e]).sum::<f64>() / ratio as f64;
                    let pooled: Vec<f64> = (0..WIDTH).map(mean).collect();
                    let key = rms_normalized(&pooled, &key_weight.data, epsilon);
                    let key = turned(key, &waves, r, place + 1 - ratio);
                    keys[closed] = key.iter().map(|v| rounded(*v, is_half)).collect();
                    stored.clone_from(&keys[closed]);
                    closed += 1;
                    pending.clear();
                }
                let asked = captures.as_ref().map_or(0, |c| c.data[r] as usize);
                if is_active && t - start < asked.min(most) {
                    captured[(t - start) * WIDTH..][..WIDTH].copy_from_slice(&stored);
                }
                let own = query.data[t * row..][..HEADS * WIDTH].chunks(WIDTH);
                let heads = own.map(|q| rms_normalized(q, &query_weight.data, epsilon));
                let heads: Vec<_> = heads.map(|q| turned(q, &waves, r, place)).collect();
                let mut chosen = selection(&heads, &keys[..closed], ratio, budget / ratio);
                chosen.extend((closed * ratio..=place).map(|j| j as f64));
                run.counts[t] = chosen.len() as f64;
                run.selected[t * line..][..chosen.len()].copy_from_slice(&chosen);
            }
            run.lengths.extend([closed as f64, pending.len() as f64]);
            held.splice(..pending.len(), pending);
        }
        run.keys.extend(keys.into_iter().flatten());
        run.buffer.extend(held.into_iter().flatten());
        run.captured.extend(captured);
    }
    let requests = past.dims[0];
    let of = |dims: &[i64], data: Vec<f64>| Reals {
        dims: dims.to_vec(),
        data,
    };
    let none = || of(&[0], Vec::new());
    let width = WIDTH as i64;
    let outputs = vec![
        of(&[TOKENS, line as i64], run.selected),
        of(&[TOKENS], run.counts),
        of(&state.dims, run.keys),
        of(&buffer.dims, run.buffer),
        none(),
        of(&[requests, 2], run.lengths),
        of(&[requests, most as i64, width], run.captured),
        none(),
        of(&[requests], run.status),
    ];
    asked(n, given, outputs)
}

/// The indexer of the operands `given`, whose output `at` is `Y`, blocks of
/// `ratio` tokens and a budget of `budget`.
fn indexer(given: &Given, at: usize, [ratio, budget]: [i64; 2]) -> Spec {
    let order = [
        "Q", "K", "QN", "KN", "COS", "SIN", "B", "N", "", "", "", "", "KS", "KB", "", "L", "C", "A",
    ];
    let capacity = given
        .iter()
        .find(|(name, _)| *name == "KS")
        .map(|(_, t)| t.dims[1]);
    let mut attrs: Vec<(&'static str, Attr)> = vec![
        ("policy_mode", s("qsa")),
        ("compress_ratio", i(ratio)),
        ("token_budget", i(budget)),
        ("state_capacity", i(capacity.expect("a state is given"))),
    ];
    if at == 6 {
        attrs.push(("state_update_capacity", i(3)));
    }
    let mut case = placed(INDEXER, &order, given, [at, 6], &attrs).exact(packed_exact);
    // Only the policy `csa`, a capture and the IndexShare interface give these.
    for output in [4, 6, 7].into_iter().filter(|output| *output != at) {
        if let Some(name) = case.nodes[0].outputs.get_mut(output) {
            name.clear();
        }
    }
    case
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let width = WIDTH as i64;
    let tables = |dims: &[i64]| [("COS", apart(dims, 5)), ("SIN", apart(dims, 6))];
    let state = |entries: i64, rows: i64, lengths: [i64; 6], past: [i64; 3]| {
        [
            ("KS", apart(&[3, entries, width], 7)),
            ("KB", apart(&[3, rows, width], 8)),
            ("L", int32(&[3, 2], &lengths)),
            ("N", int32(&[3], &past)),
        ]
    };
    let given: Given = vec![
        ("Q", apart(&[TOKENS, HEADS as i64 * width], 0)),
        ("K", apart(&[TOKENS, width], 1)),
        ("QN", apart(&[width], 2)),
        ("KN", apart(&[width], 3)),
        ("B", int32(&[4], &BOUNDS)),
    ];
    let given = with(given, &tables(&[12, width]));
    let held = with(given.clone(), &state(4, 5, [2, 2, 1, 0, 0, 1], [8, 3, 1]));
    let mut packed_as = |name: &str, given: &Given, at: usize, sizes: [i64; 2]| {
        let case = indexer(given, at, sizes);
        // The indices, the counts, the lengths and the status are integers.
        let is_integer = [0, 1, 5, 8].contains(&at);
        let case = if is_integer {
            narrowed(case, &[])
        } else {
            case
        };
        add(&format!("PackedSparseAttentionIndexer{name}"), case);
    };
    packed_as("", &held, 0, [3, 6]);
    packed_as("Counts", &held, 1, [3, 6]);
    packed_as("KeyState", &held, 2, [3, 6]);
    packed_as("Buffer", &held, 3, [3, 6]);
    packed_as("Lengths", &held, 5, [3, 6]);
    let captures = [("C", int32(&[3], &[2, 1, 7])), ("A", int32(&[1], &[1]))];
    let captured = with(held.clone(), &captures);
    packed_as("StateUpdate", &captured, 6, [3, 6]);
    let inactive = with(captured, &[("A", int32(&[1], &[0]))]);
    packed_as("StateUpdateInactive", &inactive, 6, [3, 6]);
    packed_as("Status", &held, 8, [3, 6]);

    // The first request would close a block too many, and the last says it holds
    // more than a block after its complete ones.
    let refused = with(given.clone(), &state(4, 5, [4, 2, 1, 0, 1, 7], [14, 3, 10]));
    packed_as("Refused", &refused, 0, [3, 6]);
    packed_as("RefusedKeyState", &refused, 2, [3, 6]);
    packed_as("RefusedLengths", &refused, 5, [3, 6]);
    packed_as("RefusedStatus", &refused, 8, [3, 6]);
    let beyond = with(
        given.clone(),
        &state(4, 5, [5, 0, -1, 0, 1, -1], [15, -3, 2]),
    );
    packed_as("OutOfRangeLengths", &beyond, 5, [3, 6]);
    packed_as("OutOfRangeStatus", &beyond, 8, [3, 6]);
    let mismatched = with(held.clone(), &[("N", int32(&[3], &[8, 2, 1]))]);
    packed_as("MismatchedStatus", &mismatched, 8, [3, 6]);
    let bounded = |bounds: [i64; 4]| with(held.clone(), &[("B", int32(&[4], &bounds))]);
    packed_as("LateBoundsStatus", &bounded([1, 2, 2, 6]), 8, [3, 6]);
    packed_as("CrossedBoundsStatus", &bounded([0, 4, 2, 6]), 8, [3, 6]);
    let short = bounded([0, 2, 2, 5]);
    packed_as("ShortBounds", &short, 0, [3, 6]);
    packed_as("ShortBoundsStatus", &short, 8, [3, 6]);

    let single = with(given, &state(8, 1, [3, 0, 1, 0, 0, 0], [3, 1, 0]));
    packed_as("Tokens", &single, 0, [1, 3]);

    let row = (HEADS as i64 + 1) * width;
    let mut joined = with(held, &[("Q", apart(&[TOKENS, row], 0))]);
    joined.retain(|(name, _)| *name != "K");
    let joined = with(joined, &tables(&[3, 12, 2]));
    packed_as("Packed", &joined, 0, [3, 6]);
    let halves = ["Q", "QN", "KN", "COS", "SIN", "KS", "KB"].map(|name| (name, FLOAT16));
    add(
        "PackedSparseAttentionIndexerPackedHalfKeyState",
        narrowed(indexer(&joined, 2, [3, 6]), &halves),
    );
}
