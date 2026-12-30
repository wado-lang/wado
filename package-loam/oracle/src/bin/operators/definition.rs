//! What a definition written in Rust from an operator's documentation reads of
//! the case it judges, and the cases it judges.

use half::f16;
use loam_oracle::model::{Attr, FLOAT, Node, node};

use super::{Elements, Named, Reals, Spec, T, Values, count, floats, halves, operand};

/// Operands by name, in no order.
pub(super) type Given = Vec<(&'static str, T)>;

/// Floats of at most a half, from the `from`th on, so that no two operands of a
/// case hold the same.
pub(super) fn apart(dims: &[i64], from: usize) -> T {
    let all = halves(from + count(dims));
    let values: Vec<f64> = all[from..].iter().map(|v| v / 6.0).collect();
    floats(dims, &values)
}

/// `given`, with `more` in the place of what it holds of the same names.
pub(super) fn with(mut given: Given, more: &[(&'static str, T)]) -> Given {
    given.retain(|(n, _)| !more.iter().any(|(m, _)| m == n));
    given.extend_from_slice(more);
    given
}

/// Operand `at` of `n`, which `given` holds: its elements as the node reads
/// them, rounded to a half where the case casts it to one, named `H` and its own
/// name.
pub(super) fn read(n: &Node, given: &Named, at: usize) -> Option<Reals> {
    let name = n.inputs.get(at).filter(|name| !name.is_empty())?;
    let is_own = given.iter().any(|(own, _)| own == name);
    let own = if is_own { name } else { &name[1..] };
    let (t, elements) = operand(given, own);
    let data = elements.reals().into_iter();
    Some(Reals {
        dims: t.dims.clone(),
        data: data.map(|v| rounded(v, !is_own)).collect(),
    })
}

/// `v` as an f32, or as the half of it.
pub(super) fn rounded(v: f64, is_half: bool) -> f64 {
    let single = v as f32;
    if is_half {
        f64::from(f16::from_f32(single))
    } else {
        f64::from(single)
    }
}

/// The node of `c` that `definition` computes, and whether it does over halves.
pub(super) fn defined_node<'a>(c: &'a Spec, op: &str) -> (&'a Node, bool) {
    let n = c.nodes.iter().find(|n| n.op == op);
    let n = n.expect("the case holds the node");
    (n, n.inputs[0].len() > 1)
}

pub(super) fn number(n: &Node, name: &str, fallback: f64) -> f64 {
    match n.attr(name) {
        Some(Attr::Float(v)) => *v,
        Some(Attr::Int(v)) => *v as f64,
        _ => fallback,
    }
}

pub(super) fn text<'a>(n: &'a Node, name: &str, fallback: &'a str) -> &'a str {
    match n.attr(name) {
        Some(Attr::Str(v)) => v,
        _ => fallback,
    }
}

/// The `scale` of `n`: "When 0.0 (default) uses `1/sqrt(head_size_qk)`".
pub(super) fn scale_of(n: &Node, width: usize) -> f64 {
    match number(n, "scale", 0.0) {
        0.0 => 1.0 / (width as f64).sqrt(),
        scale => scale,
    }
}

/// `x` normalized by the root of its mean square, times `weight`.
pub(super) fn rms_normalized(x: &[f64], weight: &[f64], epsilon: f64) -> Vec<f64> {
    let square = x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64;
    let by = (square + epsilon).sqrt();
    x.iter().zip(weight).map(|(v, w)| v / by * w).collect()
}

/// Turns the pairs of `row` from element `from` on by row `place` of the tables
/// `waves`, a cosine and a sine for each.
pub(super) fn turn_pairs(
    row: &mut [f64],
    waves: [&Reals; 2],
    place: usize,
    from: usize,
    is_interleaved: bool,
) {
    let pairs = waves[0].dims[1] as usize;
    for p in 0..pairs {
        let [x, y] = if is_interleaved {
            [from + 2 * p, from + 2 * p + 1]
        } else {
            [from + p, from + pairs + p]
        };
        let [c, s] = waves.map(|table| table.data[place * pairs + p]);
        [row[x], row[y]] = [c * row[x] - s * row[y], s * row[x] + c * row[y]];
    }
}

/// `row` divided by the step of each element, rounded and saturated to the
/// integers from `-limit` up to `limit`, itself left out.
pub(super) fn quantize(row: &mut [f64], steps: &[f64], limit: f64) {
    for (v, s) in row.iter_mut().zip(steps) {
        *v = (*v / s).round_ties_even().clamp(-limit, limit - 1.0);
    }
}

pub(super) fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// The values of `read`, each after its score, by the softmax of the scores, and
/// `width` zeros where nothing is read. A `sink` "contributes to the shared
/// softmax denominator but has no value vector".
pub(super) fn attended(read: &[(f64, Vec<f64>)], sink: Option<f64>, width: usize) -> Vec<f64> {
    let sum = read.iter().map(|(s, _)| s.exp()).sum::<f64>() + sink.map_or(0.0, f64::exp);
    let mut y = vec![0.0; width];
    for (score, v) in read {
        for (y, v) in y.iter_mut().zip(v) {
            *y += score.exp() / sum * v;
        }
    }
    y
}

/// The one of its `outputs` that `n` calls `Y`, or `U` where the case shows only
/// what its mask keeps of it.
pub(super) fn asked(n: &Node, given: &Named, outputs: Vec<Reals>) -> Values {
    let is_asked = |o: &String| !o.is_empty() && !o.starts_with('Z');
    let at = n.outputs.iter().rposition(is_asked);
    let y = outputs
        .into_iter()
        .nth(at.expect("the case asks for an output"))
        .expect("the node gives the output");
    let mut data = y.data;
    if n.outputs.iter().any(|o| o == "U") {
        for (v, m) in data.iter_mut().zip(operand(given, "MASK").1.floats()) {
            *v *= m;
        }
    }
    Values {
        dims: y.dims,
        data: Elements::Float(data.iter().map(|v| rounded(*v, false)).collect()),
    }
}

/// `op` of the operands `given`, each in the place `order` gives its name, whose
/// output `at` is `Y`. The node has at least `required` outputs.
pub(super) fn placed(
    op: &str,
    order: &[&str],
    given: &[(&'static str, T)],
    [at, required]: [usize; 2],
    attrs: &[(&'static str, Attr)],
) -> Spec {
    let is_given = |name: &str| given.iter().any(|(n, _)| *n == name);
    let names: Vec<&str> = order
        .iter()
        .map(|name| if is_given(name) { *name } else { "" })
        .collect();
    let outputs: Vec<String> = (0..required.max(at + 1))
        .map(|o| if o == at { "Y".into() } else { format!("Z{o}") })
        .collect();
    let outputs: Vec<&str> = outputs.iter().map(String::as_str).collect();
    let (fed, held): (Given, Given) = given.iter().cloned().partition(|(_, t)| t.ty == FLOAT);
    Spec::new(&fed, vec![node(op, &names, &outputs, attrs)])
        .inits(&held)
        .microsoft()
}
