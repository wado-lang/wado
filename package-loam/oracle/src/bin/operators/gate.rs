//! The cases of onnxruntime's gates and the normalizations that go with them.

use loam_oracle::model::{Attr, node};

use super::{Oracle, Spec, T, f, float, floats, i, over_halves, s};

const NAMES: [&str; 6] = ["A", "B", "C", "D", "E", "G"];

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    scaled_silus(add);
    gated_sums(add);
    linear_attention_gates(add);
    branchwise_norms(add);
    gated_norms(add);
    engram_gates(add);
    hyper_connections(add);
}

/// `op` over `fed`, its output `output` the one the case checks.
fn gating(op: &str, fed: Vec<T>, attrs: &[(&str, Attr)], output: usize) -> Spec {
    let names = &NAMES[..fed.len()];
    let inputs: Vec<(&str, T)> = names.iter().copied().zip(fed).collect();
    let outputs = [["Y", ""], ["O", "Y"]][output];
    let outputs = &outputs[..=output];
    let op = format!("com.microsoft.{op}");
    Spec::new(&inputs, vec![node(&op, names, outputs, attrs)]).microsoft()
}

/// Elements whose mean square an epsilon is not lost in.
fn tiny(dims: &[i64]) -> T {
    let count = dims.iter().product::<i64>();
    let values: Vec<f64> = (0..count)
        .map(|k| ((k * 7 % 13) as f64 - 6.0) / 4096.0)
        .collect();
    floats(dims, &values)
}

fn scaled_silus(add: &mut impl FnMut(&str, Spec)) {
    let x = || float(&[2, 3]);
    let scale = || floats(&[], &[-1.3]);
    let alpha = [("alpha", f(0.7))];
    add("ScaledSiLU", gating("ScaledSiLU", vec![x()], &alpha, 0));
    add(
        "ScaledSiLUDefaultAlpha",
        gating("ScaledSiLU", vec![x()], &[], 0),
    );
    let scaled = || gating("ScaledSiLU", vec![x(), scale()], &alpha, 0);
    add("ScaledSiLUGiven", scaled());
    add("ScaledSiLUHalf", over_halves(scaled(), &["A"]));
}

fn gated_sums(add: &mut impl FnMut(&str, Spec)) {
    let sum = |gate: T| vec![float(&[2, 3, 4]), tiny(&[2, 3, 4]), gate];
    let gate = || floats(&[2, 3, 1], &[0.3, 1.7, -0.9, 0.0, 2.3, 0.6]);
    add("GatedAdd", gating("GatedAdd", sum(gate()), &[], 0));
    add(
        "GatedAddHalf",
        over_halves(gating("GatedAdd", sum(gate()), &[], 0), &["A", "B", "C"]),
    );
    let mut fed = sum(float(&[2, 3, 5]));
    fed.push(float(&[5, 1]));
    let mut projected = gating("GatedAdd", fed, &[], 0);
    // onnxruntime projects a gate on CUDA alone.
    projected.oracle = Some(Oracle {
        nodes: Some(vec![
            node("MatMul", &["C", "D"], &["P"], &[]),
            node("Sigmoid", &["P"], &["S"], &[]),
            node("Mul", &["B", "S"], &["M"], &[]),
            node("Add", &["A", "M"], &["Y"], &[]),
        ]),
        ..Oracle::default()
    });
    add("GatedAddProjected", projected);
}

fn linear_attention_gates(add: &mut impl FnMut(&str, Spec)) {
    let fed = |projections: usize| {
        let mut fed = vec![
            float(&[2, 3, 2]),
            floats(&[2], &[0.4, -1.1]),
            floats(&[2], &[-0.8, -2.5]),
        ];
        fed.extend(std::iter::repeat_n(float(&[2, 3, 2]), projections));
        fed
    };
    let op = "LinearAttentionGate";
    add(op, gating(op, fed(0), &[], 0));
    add("LinearAttentionGateBeta", gating(op, fed(1), &[], 1));
    add(
        "LinearAttentionGateHalf",
        over_halves(gating(op, fed(0), &[], 0), &["A"]),
    );
}

fn branchwise_norms(add: &mut impl FnMut(&str, Spec)) {
    let of = |fed: Vec<T>, attrs: &[(&str, Attr)]| gating("BranchwiseRMSNorm", fed, attrs, 0);
    let epsilon = ("epsilon", f(0.03));
    let branches = [epsilon.clone(), ("num_branches", i(3))];
    let grouped = std::slice::from_ref(&epsilon);
    let x = || float(&[2, 3, 4]);
    let flat = || float(&[2, 12]);
    let ramp = |dims: &[i64]| {
        let count = dims.iter().product::<i64>();
        let values: Vec<f64> = (0..count).map(|k| 0.25 * k as f64 - 0.9).collect();
        floats(dims, &values)
    };
    add("BranchwiseRMSNormDefault", of(vec![tiny(&[2, 3, 4])], &[]));
    add("BranchwiseRMSNorm", of(vec![x(), ramp(&[4])], grouped));
    for (name, dims) in [("ByBranch", vec![3, 4]), ("ByElement", vec![12])] {
        add(
            &format!("BranchwiseRMSNorm{name}"),
            of(vec![x(), ramp(&dims)], grouped),
        );
        add(
            &format!("BranchwiseRMSNormFlat{name}"),
            of(vec![flat(), ramp(&dims)], &branches),
        );
    }
    let shared = || of(vec![flat(), ramp(&[4])], &branches);
    add("BranchwiseRMSNormFlat", shared());
    add("BranchwiseRMSNormHalf", over_halves(shared(), &["A"]));
}

fn hyper_connections(add: &mut impl FnMut(&str, Spec)) {
    let grouped = || float(&[2, 3, 4]);
    let flat = || float(&[2, 12]);
    let branches = ("num_branches", i(3));
    let scale = ("reduction_scale", f(0.4));
    let pre = |x: T, mix: &[i64], attrs: &[(&str, Attr)]| {
        gating("HyperConnectionPreMix", vec![x, float(mix)], attrs, 0)
    };
    let scaled = std::slice::from_ref(&scale);
    let both = [branches.clone(), scale.clone()];
    add("PreMixDefaults", pre(grouped(), &[2, 3], &[]));
    add("PreMixColumn", pre(grouped(), &[2, 3, 1], scaled));
    add("PreMixByElement", pre(grouped(), &[2, 3, 4], scaled));
    add("PreMixFlat", pre(flat(), &[2, 3], &both));
    add("PreMixFlatByElement", pre(flat(), &[2, 12], &both));
    add("PreMixFlatGrouped", pre(flat(), &[2, 3, 4], &both));
    add(
        "PreMixHalf",
        over_halves(pre(flat(), &[2, 12], &both), &["A", "B"]),
    );

    let post = |x: T, mix: &[i64], streams: bool, attrs: &[(&str, Attr)]| {
        let mut fed = vec![x, tiny(&[2, 4]), float(mix)];
        if streams {
            fed.push(float(&[2, 3, 3]));
        }
        gating("HyperConnectionPostMix", fed, attrs, 0)
    };
    let branches = std::slice::from_ref(&branches);
    add("PostMix", post(grouped(), &[2, 3], false, &[]));
    add("PostMixColumn", post(grouped(), &[2, 3, 1], true, &[]));
    add("PostMixFlat", post(flat(), &[2, 3, 4], true, branches));
    add(
        "PostMixHalf",
        over_halves(post(flat(), &[2, 3], true, branches), &["A", "B", "C", "D"]),
    );
}

fn gated_norms(add: &mut impl FnMut(&str, Spec)) {
    let of = |x: T, attrs: &[(&str, Attr)]| {
        let scale = floats(&[3], &[0.7, -1.2, 2.1]);
        gating("GatedRMSNorm", vec![x, scale, float(&[2, 2, 6])], attrs, 0)
    };
    let epsilon = ("epsilon", f(0.03));
    let x = || float(&[2, 2, 6]);
    for activation in ["silu", "swish", "sigmoid"] {
        add(
            &format!("GatedRMSNorm_{activation}"),
            of(x(), &[epsilon.clone(), ("activation", s(activation))]),
        );
    }
    add("GatedRMSNormDefaults", of(tiny(&[2, 2, 6]), &[]));
    add(
        "GatedRMSNormHalf",
        over_halves(of(x(), &[epsilon]), &["A", "B", "C"]),
    );
}

fn engram_gates(add: &mut impl FnMut(&str, Spec)) {
    let of = |keys: T, attrs: &[(&str, Attr)], output: usize| {
        let scale = |from: f64| {
            let values: Vec<f64> = (0..8).map(|k| from + 0.3 * f64::from(k)).collect();
            floats(&[2, 4], &values)
        };
        let mut fed = vec![
            keys,
            float(&[1, 3, 2, 4]),
            float(&[1, 3, 4]),
            scale(-0.7),
            scale(0.2),
        ];
        if output == 1 {
            fed.push(scale(0.5));
        }
        gating("EngramGate", fed, attrs, output)
    };
    let keys = || float(&[1, 3, 2, 4]);
    let epsilon = [("epsilon", f(0.03))];
    add("EngramGate", of(keys(), &epsilon, 0));
    add("EngramGateNormed", of(keys(), &epsilon, 1));
    add("EngramGateDefaultEpsilon", of(tiny(&[1, 3, 2, 4]), &[], 0));
    add(
        "EngramGateHalf",
        over_halves(of(keys(), &epsilon, 1), &NAMES),
    );
}
