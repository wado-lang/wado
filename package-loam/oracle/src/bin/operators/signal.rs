//! The cases of the operators of signal processing.

use loam_oracle::model::{Attr, FLOAT16, INT64, node};

use super::{
    Elements, Named, Spec, T, Values, f, float, floated, floats, i, int64, one, only_operand,
};

/// How far a transform may sit from onnxruntime's: each of its elements is a sum
/// of as many rounded products as the transform is long.
const TRANSFORMED: f32 = 2e-5;

/// `HammingWindow` of 6 at opset 29, which onnxruntime does not run: "`w[n] =
/// alpha - beta * cos(2 * pi * n / D)`", of 0.75 and 0.25.
fn weighed_exact(_: &Spec, _: &Named) -> Values {
    let at = |n: i32| 0.75 - 0.25 * (std::f64::consts::TAU * f64::from(n) / 6.0).cos();
    Values {
        dims: vec![6],
        data: Elements::Float((0..6).map(|n| f64::from(at(n) as f32)).collect()),
    }
}

/// `DFT` along axis 1 of `A`, whose axis 0 holds 1, "`y[m, k] = \sum_{n=0}^{N-1}
/// e^{-2 \pi j \frac{k n}{N} } x[m, n]`", in f64. With `inverse`, "`x[m, n] =
/// \frac{1}{N} \sum_{k=0}^{N-1} e^{2 \pi j \frac{k n}{N} } y[m, k]`". onnxruntime
/// sits up to 3e-3 from it over 600 elements.
fn long_exact(c: &Spec, given: &Named) -> Values {
    let (a, values) = only_operand(given);
    let mut dims = a.dims.clone();
    let length = dims[1] as usize;
    let parts = dims.pop().expect("DFT reads a signal") as usize;
    let signals: usize = dims[2..].iter().map(|d| *d as usize).product();
    let has = |name: &str| c.nodes[0].attr(name).is_some();
    let bins = if has("onesided") {
        length / 2 + 1
    } else {
        length
    };
    let [turn, weight] = if has("inverse") {
        [1.0, 1.0 / length as f64]
    } else {
        [-1.0, 1.0]
    };
    let mut data = Vec::new();
    for k in 0..bins {
        for signal in 0..signals {
            let mut sum = [0.0, 0.0];
            let numbers = values.floats().chunks(parts).skip(signal).step_by(signals);
            for (n, x) in numbers.enumerate() {
                let angle = turn * std::f64::consts::TAU * (k * n % length) as f64 / length as f64;
                let [re, im] = [x[0], if parts == 2 { x[1] } else { 0.0 }];
                sum[0] += re * angle.cos() - im * angle.sin();
                sum[1] += re * angle.sin() + im * angle.cos();
            }
            data.extend(sum.map(|y| f64::from((y * weight) as f32)));
        }
    }
    dims[1] = bins as i64;
    dims.push(2);
    Values {
        dims,
        data: Elements::Float(data),
    }
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    windows(add);
    mel_weights(add);
    transforms(add);
    frames(add);
}

fn windows(add: &mut impl FnMut(&str, Spec)) {
    let window = |op: &str, size: i64, attrs: &[(&str, Attr)]| {
        Spec::new(&[], one(op, &["N"], attrs))
            .inits(&[("N", int64(&[], &[size]))])
            .opset(17)
    };
    for op in ["HannWindow", "HammingWindow", "BlackmanWindow"] {
        add(op, window(op, 10, &[]));
        add(
            &format!("{op}Symmetric"),
            window(op, 9, &[("periodic", i(0))]),
        );
    }
    add(
        "HammingWindowWeighed",
        window("HammingWindow", 6, &[("alpha", f(0.75)), ("beta", f(0.25))])
            .opset(29)
            .exact(weighed_exact),
    );
    add(
        "HannWindowF16",
        Spec::new(
            &[],
            floated(vec![node(
                "HannWindow",
                &["N"],
                &["M"],
                &[("output_datatype", i(FLOAT16.into()))],
            )]),
        )
        .inits(&[("N", int64(&[], &[7]))])
        .opset(17),
    );
    // Its greatest element is a 1, which a cosine a little short truncates to 0.
    add(
        "HannWindowI64",
        window("HannWindow", 8, &[("output_datatype", i(INT64.into()))])
            .out(INT64)
            .decided_by_rounding(),
    );
}

fn mel_weights(add: &mut impl FnMut(&str, Spec)) {
    let mel = |numbers: [i64; 3], edges: [f64; 2]| {
        Spec::new(&[], one("MelWeightMatrix", &["B", "D", "S", "L", "U"], &[]))
            .inits(&[
                ("B", int64(&[], &[numbers[0]])),
                ("D", int64(&[], &[numbers[1]])),
                ("S", int64(&[], &[numbers[2]])),
                ("L", floats(&[], &[edges[0]])),
                ("U", floats(&[], &[edges[1]])),
            ])
            .opset(17)
    };
    // Bands narrower than a bin, and bands of several.
    add("MelWeightMatrix", mel([8, 16, 8192], [0.0, 4096.0]));
    add("MelWeightMatrixWide", mel([5, 64, 16000], [100.0, 7600.0]));
}

fn transforms(add: &mut impl FnMut(&str, Spec)) {
    // `lengths`: the length asked for and the axis, each where it is given.
    let dft = |a: T, lengths: [Option<i64>; 2], attrs: &[(&str, Attr)]| {
        let [length, axis] = lengths;
        let mut names = vec!["A"];
        let mut inits = Vec::new();
        if let Some(n) = length {
            inits.push(("N", int64(&[], &[n])));
        }
        if let Some(at) = axis {
            inits.push(("X", int64(&[], &[at])));
        }
        names.push(if length.is_some() { "N" } else { "" });
        names.push(if axis.is_some() { "X" } else { "" });
        while names.last() == Some(&"") {
            names.pop();
        }
        Spec::new(&[("A", a)], one("DFT", &names, attrs))
            .inits(&inits)
            .opset(20)
            .summed_within(TRANSFORMED)
    };
    let onesided = ("onesided", i(1));
    let inverse = ("inverse", i(1));
    let neither = [None, None];
    add("DFT", dft(float(&[2, 5, 1]), neither, &[]));
    add("DFTComplex", dft(float(&[2, 6, 2]), neither, &[]));
    add("DFTAxis", dft(float(&[2, 4, 3, 1]), [None, Some(1)], &[]));
    add("DFTPadded", dft(float(&[2, 5, 1]), [Some(8), None], &[]));
    add(
        "DFTCropped",
        dft(float(&[2, 6, 3, 2]), [Some(4), Some(1)], &[]),
    );
    add(
        "DFTOnesided",
        dft(float(&[2, 7, 1]), neither, std::slice::from_ref(&onesided)),
    );
    add(
        "DFTInverse",
        dft(float(&[2, 6, 2]), neither, std::slice::from_ref(&inverse)),
    );
    add(
        "DFTInverseOnesided",
        dft(
            float(&[2, 4, 2]),
            neither,
            &[onesided.clone(), inverse.clone()],
        ),
    );
    add(
        "DFTInverseOnesidedOdd",
        dft(
            float(&[2, 4, 2]),
            [Some(7), None],
            &[onesided.clone(), inverse.clone()],
        ),
    );
    // Long enough that Loam splits it by its factors.
    let long = |a: T, attrs: &[(&str, Attr)]| {
        dft(a, [None, Some(1)], attrs)
            .exact(long_exact)
            .summed_within(1e-4)
    };
    add("DFTSplit", long(float(&[1, 600, 2]), &[]));
    add("DFTSplitOnesided", long(float(&[1, 600, 1]), &[onesided]));
    add("DFTSplitInverse", long(float(&[1, 600, 2]), &[inverse]));
    add("DFTSplitAxis", long(float(&[1, 600, 3, 1]), &[]));
    // onnxruntime computes its `Rfft` on CUDA alone.
    let real = [
        ("normalized", i(0)),
        ("onesided", i(1)),
        ("signal_ndim", i(1)),
    ];
    add(
        "Rfft",
        Spec::new(
            &[("A", float(&[2, 3, 6]))],
            one("com.microsoft.Rfft", &["A"], &real),
        )
        .opset(20)
        .microsoft()
        .by(
            &[("LAST", int64(&[1], &[-1]))],
            vec![
                node("Unsqueeze", &["A", "LAST"], &["AU"], &[]),
                node("DFT", &["AU"], &["Y"], &[("onesided", i(1))]),
            ],
        )
        .summed_within(TRANSFORMED),
    );
    add(
        "DFTBefore20",
        Spec::new(&[("A", float(&[2, 4, 3, 1]))], one("DFT", &["A"], &[]))
            .opset(17)
            .summed_within(TRANSFORMED),
    );
}

fn frames(add: &mut impl FnMut(&str, Spec)) {
    let window = [0.0, 0.5, 1.0, 0.75, 0.25, 0.5];
    let stft = |a: T, names: &[&str], attrs: &[(&str, Attr)]| {
        let inits: Vec<_> = [
            ("P", int64(&[], &[3])),
            ("W", floats(&[6], &window)),
            ("L", int64(&[], &[5])),
        ]
        .into_iter()
        .filter(|(n, _)| names.contains(n))
        .collect();
        Spec::new(&[("A", a)], one("STFT", names, attrs))
            .inits(&inits)
            .opset(17)
            .summed_within(TRANSFORMED)
    };
    add("STFT", stft(float(&[2, 16, 1]), &["A", "P", "W"], &[]));
    add(
        "STFTUnweighed",
        stft(float(&[2, 16, 1]), &["A", "P", "", "L"], &[]),
    );
    add(
        "STFTTwosided",
        stft(float(&[2, 16, 1]), &["A", "P", "W"], &[("onesided", i(0))]),
    );
    add(
        "STFTComplex",
        stft(float(&[2, 16, 2]), &["A", "P", "W"], &[("onesided", i(0))]),
    );
}
