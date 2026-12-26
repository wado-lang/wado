//! The cases of `SparseAttentionIndexer`, which no kernel of onnxruntime's CPU
//! computes, so a definition written from its documentation judges them.

use loam_oracle::model::{Attr, FLOAT16, INT32};

use super::definition::{Given, apart, asked, defined_node, number, placed, read, scale_of, with};
use super::{Named, Reals, Spec, Values, i, int64, integers, narrowed, s};

const INDEXER: &str = "com.microsoft.SparseAttentionIndexer";

/// The batch, the tokens, the heads of a query and the elements of each.
const SIZES: [usize; 4] = [2, 3, 2, 4];

/// `x` normalized by the root of its mean square, times `weight`.
fn normalized(x: &[f64], weight: &[f64], epsilon: f64) -> Vec<f64> {
    let square = x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64;
    let by = (square + epsilon).sqrt();
    x.iter().zip(weight).map(|(v, w)| v / by * w).collect()
}

/// `x` whose first elements turn by the row of the tables `waves`, the cosines
/// and the sines of each, for position `at` of batch entry `b`.
fn turned(mut x: Vec<f64>, waves: &[Reals; 2], b: usize, at: usize) -> Vec<f64> {
    let dims = &waves[0].dims;
    let count = dims[dims.len() - 1] as usize;
    let own = if dims.len() == 3 {
        b * dims[1] as usize + at
    } else {
        at
    };
    let [cos, sin] = waves.each_ref().map(|table| &table.data[own * count..]);
    let given = x.clone();
    let half = count / 2;
    for e in 0..half {
        x[e] = given[e] * cos[e] - given[half + e] * sin[e];
        x[half + e] = given[half + e] * cos[half + e] + given[e] * sin[half + e];
    }
    x
}

fn indexer_exact(c: &Spec, given: &Named) -> Values {
    let (n, _) = defined_node(c, INDEXER);
    let get = |at: usize| read(n, given, at).expect("the operand is given");
    let [batch, steps, heads, width] = SIZES;
    let [query, query_weight, key_weight, past] = [0, 2, 3, 7].map(get);
    let waves = [4, 5].map(get);
    let row = query.dims[2] as usize;
    let token = |b: usize, t: usize| &query.data[(b * steps + t) * row..][..row];
    let own_key = read(n, given, 1);
    let new_key = |b: usize, t: usize| match &own_key {
        Some(key) => key.data[(b * steps + t) * width..][..width].to_vec(),
        None => token(b, t)[heads * width..].to_vec(),
    };
    let held = past.dims[1] as usize;
    let valid = read(n, given, 12).map(|v| v.data[0] as usize);
    let start = valid.unwrap_or(held);
    let mask = read(n, given, 6);
    let [ratio, budget] = ["compress_ratio", "token_budget"].map(|a| number(n, a, 0.0) as usize);
    let epsilon = number(n, "epsilon", 1e-6);
    let scale = scale_of(n, width);
    let mut chosen = Vec::new();
    let mut present = Vec::new();
    for b in 0..batch {
        let past = past.data[b * held * width..][..held * width].chunks(width);
        let mut keys: Vec<Vec<f64>> = past.map(<[f64]>::to_vec).collect();
        keys.resize(held.max(start + steps), Vec::new());
        for t in 0..steps {
            keys[start + t] = new_key(b, t);
        }
        let is_shown = |j: &usize| match &mask {
            Some(mask) => mask.data[b * mask.dims[1] as usize + j] != 0.0,
            None => true,
        };
        for t in 0..steps {
            let seen: Vec<usize> = (0..=start + t).filter(is_shown).collect();
            let blocks = seen.chunks_exact(ratio);
            let trailing = blocks.remainder();
            let mut scored: Vec<(f64, &[usize])> = blocks
                .map(|block| {
                    let mean = |e: usize| block.iter().map(|j| keys[*j][e]).sum::<f64>();
                    let pooled: Vec<f64> = (0..width).map(|e| mean(e) / ratio as f64).collect();
                    let key = normalized(&pooled, &key_weight.data, epsilon);
                    let key = turned(key, &waves, b, block[0]);
                    let by_head = token(b, t)[..heads * width].chunks(width).map(|q| {
                        let q = normalized(q, &query_weight.data, epsilon);
                        let q = turned(q, &waves, b, start + t);
                        let dot: f64 = q.iter().zip(&key).map(|(q, k)| q * k).sum();
                        dot.max(0.0)
                    });
                    (scale * by_head.sum::<f64>(), block)
                })
                .collect();
            // Stable, so the earlier of two that tie stays first.
            scored.sort_by(|(a, _), (b, _)| b.total_cmp(a));
            let kept = scored.iter().take(budget / ratio);
            let mut line: Vec<f64> = kept
                .flat_map(|(_, block)| *block)
                .chain(trailing)
                .map(|j| *j as f64)
                .collect();
            line.resize(budget + ratio - 1, -1.0);
            chosen.extend(line);
        }
        present.extend(keys.into_iter().flatten());
    }
    let capacity = (budget + ratio - 1) as i64;
    let selected = Reals {
        dims: vec![batch as i64, steps as i64, capacity],
        data: chosen,
    };
    let length = (present.len() / batch / width) as i64;
    let present = Reals {
        dims: vec![batch as i64, length, width as i64],
        data: present,
    };
    asked(n, given, vec![selected, present])
}

/// `SparseAttentionIndexer` of the operands `given`, whose output `at` is `Y`,
/// cast from the integers it holds.
fn indexer(given: &Given, at: usize, [ratio, budget]: [i64; 2]) -> Spec {
    let order = [
        "Q", "K", "QN", "KN", "COS", "SIN", "M", "PK", "", "", "", "", "N",
    ];
    let attrs: [(&'static str, Attr); 3] = [
        ("policy_mode", s("qsa")),
        ("compress_ratio", i(ratio)),
        ("token_budget", i(budget)),
    ];
    let case = placed(INDEXER, &order, given, [at, 2], &attrs).exact(indexer_exact);
    if at == 0 { narrowed(case, &[]) } else { case }
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let [batch, steps, heads, width] = SIZES.map(|extent| extent as i64);
    let tables = |dims: &[i64]| [("COS", apart(dims, 5)), ("SIN", apart(dims, 6))];
    let given: Given = vec![
        ("Q", apart(&[batch, steps, heads * width], 0)),
        ("K", apart(&[batch, steps, width], 1)),
        ("QN", apart(&[width], 2)),
        ("KN", apart(&[width], 3)),
        ("PK", apart(&[batch, 9, width], 4)),
    ];
    let given = with(given, &tables(&[12, width]));
    add("SparseAttentionIndexer", indexer(&given, 0, [2, 4]));
    add("SparseAttentionIndexerKey", indexer(&given, 1, [2, 4]));
    add(
        "SparseAttentionIndexerFewBlocks",
        indexer(&given, 0, [5, 20]),
    );
    add("SparseAttentionIndexerTokens", indexer(&given, 0, [1, 3]));

    // The first entry is padded at its start, and the second in its middle.
    let shown = [
        [0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1],
        [1, 1, 0, 1, 0, 1, 1, 1, 1, 1, 0, 1],
    ];
    let mask = |length: usize| {
        let rows: Vec<i64> = shown
            .iter()
            .flat_map(|row| row[..length].to_vec())
            .collect();
        ("M", int64(&[batch, length as i64], &rows))
    };
    let masked = with(given.clone(), &[mask(12)]);
    add("SparseAttentionIndexerMask", indexer(&masked, 0, [3, 6]));

    let buffer = [mask(7), ("N", integers(INT32, &[1], &[4]))];
    let buffered = with(given.clone(), &buffer);
    let buffered = with(buffered, &tables(&[batch, 12, 2]));
    add(
        "SparseAttentionIndexerBuffer",
        indexer(&buffered, 0, [2, 4]),
    );
    add(
        "SparseAttentionIndexerBufferKey",
        indexer(&buffered, 1, [2, 4]),
    );

    let row = (heads + 1) * width;
    let mut joined = with(given, &[("Q", apart(&[batch, steps, row], 0))]);
    joined.retain(|(name, _)| *name != "K");
    let held = ["Q", "QN", "KN", "COS", "SIN", "PK"].map(|name| (name, FLOAT16));
    let mut half = indexer(&joined, 1, [2, 4]);
    half = narrowed(half, &held);
    add("SparseAttentionIndexerPackedHalfKey", half);
    add("SparseAttentionIndexerPacked", indexer(&joined, 0, [2, 4]));
}
