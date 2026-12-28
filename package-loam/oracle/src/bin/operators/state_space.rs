//! The cases of selective state spaces. onnxruntime computes `Mamba2Verify` on
//! CUDA alone, so a definition written from its documentation judges it.

use half::bf16;
use loam_oracle::model::{Attr, BFLOAT16, INT32};

use super::definition::{Given, apart, asked, number, placed, rms_normalized, with};
use super::{Named, Reals, Spec, T, Values, f, floats, i, integers, narrowed, operand};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    verified(add);
}

const VERIFY: &str = "com.microsoft.Mamba2Verify";

/// The operands of `VERIFY`, in its order. The first five but `Z` are BF16s.
const ORDER: [&str; 10] = ["P", "H", "Z", "K", "B", "T", "N", "D", "W", "R"];

/// The heads, the elements of each, the states of each, and the groups.
const SIZES: [usize; 4] = [4, 2, 3, 2];

/// The elements a token of the heads holds, and the channels of its
/// convolution.
fn widths() -> [usize; 2] {
    let [heads, width, depth, groups] = SIZES;
    [heads * width, heads * width + 2 * groups * depth]
}

/// `tokens` after snapshot `row` of `slots`.
fn operands(tokens: i64, slots: i64, row: i64) -> Given {
    let [inner, channels] = widths().map(|n| n as i64);
    let [heads, width, depth, _] = SIZES.map(|n| n as i64);
    let floats_ = [
        ("P", vec![tokens, inner + channels + heads]),
        ("H", vec![slots, channels, 3]),
        ("Z", vec![slots, heads, depth, width]),
        ("K", vec![channels, 4]),
        ("B", vec![channels]),
        ("T", vec![heads]),
        ("N", vec![heads]),
        ("D", vec![heads]),
        ("W", vec![inner]),
    ];
    let mut all: Given = floats_
        .into_iter()
        .enumerate()
        .map(|(from, (name, dims))| (name, apart(&dims, from)))
        .collect();
    all.push(("R", integers(INT32, &[1], &[row])));
    all
}

/// Output `output` of `VERIFY` over `given`.
fn verify(given: &Given, output: usize) -> Spec {
    let [heads, width, depth, groups] = SIZES.map(|n| i(n as i64));
    let attrs: [(&'static str, Attr); 6] = [
        ("heads", heads),
        ("head_dim", width),
        ("d_state", depth),
        ("n_groups", groups),
        ("epsilon", f(1e-3)),
        ("time_step_min", f(0.625)),
    ];
    let case = placed(VERIFY, &ORDER, given, [output, 3], &attrs);
    let held = ["P", "H", "K", "B"].map(|name| (name, BFLOAT16));
    narrowed(case, &held).exact(verify_exact)
}

fn verified(add: &mut impl FnMut(&str, Spec)) {
    let outputs = ["", "Convolved", "States", "Mixed", "Readout"];
    for (output, name) in outputs.into_iter().enumerate() {
        // Snapshots the tokens leave as they are follow theirs.
        add(
            &format!("Mamba2Verify{name}"),
            verify(&operands(2, 3, 1), output),
        );
    }
    // More tokens than snapshots, which hold the last.
    for output in [1, 2] {
        add(
            &format!("Mamba2VerifyTrailing{}", outputs[output]),
            verify(&operands(4, 3, 2), output),
        );
    }
    let [_, channels] = widths();
    let kernels = apart(&[channels as i64, 1, 4], 3);
    let apart_axis = with(operands(1, 1, 0), &[("K", kernels)]);
    add("Mamba2VerifySingle", verify(&apart_axis, 0));
    // "Softplus uses raw directly when raw>20", and the clamp holds the least.
    let steps: T = floats(&[4], &[30.0, -30.0, 0.0, 1.0]);
    let clamped = with(operands(2, 2, 0), &[("T", steps)]);
    add("Mamba2VerifySteps", verify(&clamped, 4));
    // "If state_row is outside [0,slots), rows 0..min(R,slots)-1 of
    // conv_snapshots and ssm_snapshots and all of Y, xbc and readout are NaN".
    for (row, name) in [(3, "Past"), (-1, "Before")] {
        add(
            &format!("Mamba2Verify{name}"),
            verify(&operands(2, 3, row), 2).decided_by_rounding(),
        );
    }
    add(
        "Mamba2VerifyPastAll",
        verify(&operands(2, 3, 3), 0).decided_by_rounding(),
    );
}

fn silu(x: f64) -> f64 {
    x / (1.0 + (-x).exp())
}

/// `Mamba2Verify`, from its documentation.
fn verify_exact(c: &Spec, given: &Named) -> Values {
    let n = c.nodes.iter().find(|n| n.op == VERIFY);
    let n = n.expect("the case holds the node");
    let narrow = |v: f64| f64::from(bf16::from_f32(v as f32));
    let read = |name: &str| -> Vec<f64> { operand(given, name).1.reals() };
    let [given_rows, history, kernels, bias] =
        ["P", "H", "K", "B"].map(|name| read(name).into_iter().map(narrow).collect::<Vec<_>>());
    let [states, step_bias, decay, skip, weight, row] = ["Z", "T", "N", "D", "W", "R"].map(read);
    let [heads, width, depth, groups] = SIZES;
    let [inner, channels] = widths();
    let hidden = inner + channels + heads;
    let tokens = given_rows.len() / hidden;
    let slots = history.len() / (channels * 3);
    let is_held = (0.0..slots as f64).contains(&row[0]);
    let start = if is_held { row[0] as usize } else { 0 };

    let mut past = history[start * channels * 3..(start + 1) * channels * 3].to_vec();
    let state_size = heads * depth * width;
    let mut state = states[start * state_size..(start + 1) * state_size].to_vec();
    let [mut y, mut mixed, mut readout] = [Vec::new(), Vec::new(), Vec::new()];
    let [mut kept_past, mut kept_state] = [Vec::new(), Vec::new()];
    for token in given_rows.chunks(hidden) {
        let (gate, rest) = token.split_at(inner);
        let (fed, raw) = rest.split_at(channels);
        let mut xbc = Vec::new();
        for (channel, x) in fed.iter().enumerate() {
            let taps = &mut past[channel * 3..(channel + 1) * 3];
            let kernel = &kernels[channel * 4..(channel + 1) * 4];
            let before: f64 = taps.iter().zip(kernel).map(|(x, w)| x * w).sum();
            xbc.push(narrow(silu(before + x * kernel[3] + bias[channel])));
            taps.rotate_left(1);
            taps[2] = *x;
        }
        let (x, driven) = xbc.split_at(inner);
        let (b, read_by) = driven.split_at(groups * depth);
        let mut own = vec![0.0; inner];
        for head in 0..heads {
            let least = number(n, "time_step_min", f64::NAN);
            let step = (raw[head] + step_bias[head]).exp().ln_1p().max(least);
            let group = head * groups / heads * depth;
            for at in 0..width {
                let x = x[head * width + at];
                let mut sum = skip[head] * x;
                for d in 0..depth {
                    let s = &mut state[(head * depth + d) * width + at];
                    *s = (decay[head] * step).exp() * *s + step * x * b[group + d];
                    sum += read_by[group + d] * *s;
                }
                own[head * width + at] = sum;
            }
        }
        let gated: Vec<f64> = own.iter().zip(gate).map(|(o, g)| o * silu(*g)).collect();
        let size = inner / groups;
        for (row, weight) in gated.chunks(size).zip(weight.chunks(size)) {
            let epsilon = number(n, "epsilon", f64::NAN);
            y.extend(rms_normalized(row, weight, epsilon).into_iter().map(narrow));
        }
        mixed.extend(xbc);
        readout.extend(own);
        kept_past.push(past.clone());
        kept_state.push(state.clone());
    }
    if !is_held {
        let all = kept_past.iter_mut().chain(&mut kept_state);
        for v in all.chain([&mut y, &mut mixed, &mut readout]).flatten() {
            *v = f64::NAN;
        }
    }
    // The last tokens' snapshots, and after them what the slots held.
    let snapshots = |kept: Vec<Vec<f64>>, held: &[f64]| -> Vec<f64> {
        let latest = &kept[tokens.saturating_sub(slots)..];
        let mut all = latest.concat();
        all.extend(&held[all.len()..]);
        all
    };
    let rows = |data: Vec<f64>| Reals {
        dims: vec![tokens as i64, (data.len() / tokens) as i64],
        data,
    };
    let like = |name: &str, data: Vec<f64>| Reals {
        dims: operand(given, name).0.dims.clone(),
        data,
    };
    asked(
        n,
        given,
        vec![
            rows(y),
            like("H", snapshots(kept_past, &history)),
            like("Z", snapshots(kept_state, &states)),
            rows(mixed),
            rows(readout),
        ],
    )
}
