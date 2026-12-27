//! The cases of the support vector machines of `ai.onnx.ml`.

use loam_oracle::model::Attr;

use super::classical::{
    classified, each_row, highest, listed, reals, showing, table, transformed, whole,
};
use super::definition::{dot, text};
use super::{Named, Spec, T, Values, floats, i, int64, ints, one, s};

type Attrs = Vec<(&'static str, Attr)>;

/// The kernel of `row` and each support vector of `c`.
fn kernels(c: &Spec, row: &[f64]) -> Vec<f64> {
    let vectors = listed(c, "support_vectors");
    let params = listed(c, "kernel_params");
    let one = |v: &[f64]| {
        let shifted = params[0] * dot(row, v) + params[1];
        let far: f64 = row.iter().zip(v).map(|(a, b)| (a - b) * (a - b)).sum();
        match text(&c.nodes[0], "kernel_type", "LINEAR") {
            "POLY" => shifted.powf(params[2]),
            "SIGMOID" => shifted.tanh(),
            "RBF" => (-params[0] * far).exp(),
            _ => dot(row, v),
        }
    };
    vectors.chunks(row.len()).map(one).collect()
}

/// The score of each two classes `i < j` of `c`, over the kernels of a row: a
/// vector of `i` weighs in by its coefficient `j - 1`, and one of `j` by its
/// coefficient `i`.
fn margins(c: &Spec, kernels: &[f64]) -> Vec<(usize, usize, f64)> {
    let counts = whole(c, "vectors_per_class");
    let coefficients = listed(c, "coefficients");
    let rho = listed(c, "rho");
    let starts: Vec<usize> = (0..=counts.len())
        .map(|class| counts[..class].iter().sum::<i64>() as usize)
        .collect();
    let of = |class: usize, row: usize| -> f64 {
        (starts[class]..starts[class + 1])
            .map(|v| coefficients[row * kernels.len() + v] * kernels[v])
            .sum()
    };
    let mut margins = Vec::new();
    for i in 0..counts.len() {
        for j in i + 1..counts.len() {
            margins.push((i, j, of(i, j - 1) + of(j, i) + rho[margins.len()]));
        }
    }
    margins
}

/// The probabilities of the classes, which add up to 1 and make the sum over `i`
/// and `j` of `(r_ji p_i - r_ij p_j)^2` least, by moving to and fro between two
/// at a time what makes it least for the two. `r_ij` is the probability of `i`
/// against `j`, `1 / (1 + exp(a s + b))` of their score `s`.
fn coupled(c: &Spec, margins: &[(usize, usize, f64)]) -> Vec<f64> {
    let classes = whole(c, "vectors_per_class").len();
    let (slopes, shifts) = (listed(c, "prob_a"), listed(c, "prob_b"));
    let mut r = vec![vec![0.0; classes]; classes];
    for (pair, (i, j, s)) in margins.iter().enumerate() {
        r[*i][*j] = 1.0 / (1.0 + (slopes[pair] * s + shifts[pair]).exp());
        r[*j][*i] = 1.0 - r[*i][*j];
    }
    let slope = |p: &[f64], i: usize| -> f64 {
        (0..classes)
            .map(|j| r[j][i] * (r[j][i] * p[i] - r[i][j] * p[j]))
            .sum()
    };
    let bend = |i: usize| -> f64 { (0..classes).map(|j| r[j][i] * r[j][i]).sum() };
    let mut p = vec![1.0 / classes as f64; classes];
    for _ in 0..10_000 {
        for i in 0..classes {
            for j in i + 1..classes {
                let across = bend(i) + bend(j) + 2.0 * r[j][i] * r[i][j];
                let moved = (slope(&p, j) - slope(&p, i)) / across;
                p[i] += moved;
                p[j] -= moved;
            }
        }
    }
    p
}

/// `SVMClassifier` with support vectors, as LIBSVM computes one. onnxruntime
/// stops an iteration towards the probabilities within 0.005 of them, shared
/// between the classes.
fn voted_exact(c: &Spec, given: &Named) -> Values {
    let classes = whole(c, "vectors_per_class").len();
    let rows = each_row(&given[0].1, |row| {
        let margins = margins(c, &kernels(c, row));
        let mut votes = vec![0.0; classes];
        for (i, j, s) in &margins {
            votes[if *s > 0.0 { *i } else { *j }] += 1.0;
        }
        (coupled(c, &margins), highest(&votes))
    });
    classified(c, "classlabels_ints", &rows)
}

/// `SVMClassifier` without support vectors: a linear model for each class, whose
/// scores are what the class on top is the highest of. onnxruntime puts the
/// second of two on top wherever its score is above 0.
fn linear_exact(c: &Spec, given: &Named) -> Values {
    let coefficients = listed(c, "coefficients");
    let rho = listed(c, "rho")[0];
    let rows = each_row(&given[0].1, |row| {
        let own = coefficients.chunks(row.len());
        let scores: Vec<f64> = own.map(|w| dot(w, row) + rho).collect();
        let best = highest(&scores);
        (scores, best)
    });
    classified(c, "classlabels_ints", &rows)
}

/// `SVMRegressor` without support vectors, whose `post_transform` "indicates the
/// transform to apply to the score". onnxruntime applies none.
fn regressed_exact(c: &Spec, given: &Named) -> Values {
    let coefficients = listed(c, "coefficients");
    let rho = listed(c, "rho")[0];
    table(&each_row(&given[0].1, |row| {
        transformed(c, &[dot(&coefficients, row) + rho])
    }))
}

/// A node of `op`, which states each attribute that onnxruntime requires.
fn machine(op: &str, x: &T, attrs: &[(&'static str, Attr)]) -> Spec {
    let mut given = attrs.to_vec();
    for (name, value) in [
        ("kernel_type", s("LINEAR")),
        ("kernel_params", reals(&[0.5, 0.25, 2.0])),
        ("post_transform", s("NONE")),
    ] {
        if !given.iter().any(|(n, _)| *n == name) {
            given.push((name, value));
        }
    }
    let nodes = one(&format!("ai.onnx.ml.{op}"), &["A"], &given);
    Spec::new(&[("A", x.clone())], nodes).learned(1)
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let x = floats(&[4, 2], &[-1.0, 0.0, 0.5, 2.0, 1.0, -1.0, 2.0, 0.5]);
    regressors(add, &x);
    classifiers(add, &x);
}

/// Four support vectors of two features.
const VECTORS: [f64; 8] = [1.0, 0.5, -0.5, 1.0, 0.0, -1.0, 2.0, 1.0];

fn regressors(add: &mut impl FnMut(&str, Spec), x: &T) {
    let of = |kernel: &str| {
        vec![
            ("kernel_type", s(kernel)),
            ("support_vectors", reals(&VECTORS[..6])),
            ("n_supports", i(3)),
            ("coefficients", reals(&[0.5, -1.0, 0.25])),
            ("rho", reals(&[0.125])),
        ]
    };
    for kernel in ["LINEAR", "POLY", "RBF", "SIGMOID"] {
        let case = machine("SVMRegressor", x, &of(kernel));
        add(&format!("SVMRegressor{kernel}"), case);
    }
    let mut anomaly = of("RBF");
    anomaly.push(("one_class", i(1)));
    add("SVMRegressorOneClass", machine("SVMRegressor", x, &anomaly));
    let mut plain = vec![
        ("coefficients", reals(&[0.5, -1.0])),
        ("rho", reals(&[0.125])),
    ];
    add("SVMRegressorPlain", machine("SVMRegressor", x, &plain));
    plain.push(("post_transform", s("LOGISTIC")));
    let case = machine("SVMRegressor", x, &plain).exact(regressed_exact);
    add("SVMRegressorLOGISTIC", case);
}

fn classifiers(add: &mut impl FnMut(&str, Spec), x: &T) {
    let of = |x: &T, attrs: &Attrs, more: &[(&'static str, Attr)], shown: &str| {
        let given = [attrs.as_slice(), more].concat();
        showing(machine("SVMClassifier", x, &given), shown)
    };
    let transform = |name: &str| [("post_transform", s(name))];
    let two = vec![
        ("kernel_type", s("RBF")),
        ("support_vectors", reals(&VECTORS)),
        ("vectors_per_class", ints(&[2, 2])),
        ("coefficients", reals(&[0.5, 1.0, -0.75, -0.25])),
        ("rho", reals(&[-0.25])),
        ("classlabels_ints", ints(&[4, 6])),
    ];
    let three = vec![
        ("kernel_type", s("SIGMOID")),
        ("support_vectors", reals(&VECTORS)),
        ("vectors_per_class", ints(&[1, 2, 1])),
        (
            "coefficients",
            reals(&[0.5, -1.0, 0.75, -0.25, 1.0, 0.25, -0.5, -1.5]),
        ),
        ("rho", reals(&[0.125, -0.25, 0.0625])),
        ("classlabels_ints", ints(&[4, 6, 8])),
    ];
    for (name, attrs) in [("Two", &two), ("Three", &three)] {
        add(&format!("SVMClassifier{name}Label"), of(x, attrs, &[], "Y"));
        for how in ["NONE", "LOGISTIC", "SOFTMAX"] {
            let case = of(x, attrs, &transform(how), "Z");
            add(&format!("SVMClassifier{name}{how}"), case);
        }
    }
    let whole = int64(&[3, 2], &[0, 1, 1, 0, 2, 3]);
    add("SVMClassifierInt64", of(&whole, &three, &[], "Z"));

    let odds = |a: &[f64], b: &[f64]| [("prob_a", reals(a)), ("prob_b", reals(b))];
    let sure = odds(&[-1.5], &[0.25]);
    let case = of(x, &two, &sure, "Z").exact(voted_exact);
    add("SVMClassifierTwoProbabilities", case);
    let sure = odds(&[-1.5, -2.0, -1.0], &[0.25, 0.0, -0.5]);
    let case = of(x, &three, &sure, "Z").exact(voted_exact);
    add("SVMClassifierThreeProbabilities", case);
    add(
        "SVMClassifierThreeProbabilitiesLabel",
        of(x, &three, &sure, "Y"),
    );
    let four = vec![
        ("support_vectors", reals(&VECTORS)),
        ("vectors_per_class", ints(&[1, 1, 1, 1])),
        (
            "coefficients",
            reals(&[
                0.5, -1.0, 0.75, -0.25, 1.0, 0.25, -0.5, -1.5, 1.0, 2.0, 0.5, -0.5,
            ]),
        ),
        ("rho", reals(&[0.125, -0.25, 0.0625, 0.0, 0.5, -0.5])),
        ("classlabels_ints", ints(&[4, 6, 8, 9])),
    ];
    let sure = odds(
        &[-1.5, -2.0, -1.0, -1.0, -0.5, -1.0],
        &[0.25, 0.0, -0.5, 0.0, 0.0, 0.0],
    );
    add("SVMClassifierFourLabel", of(x, &four, &[], "Y"));
    add("SVMClassifierFourNONE", of(x, &four, &[], "Z"));
    let sure = [&sure[..], &transform("LOGISTIC")].concat();
    let case = of(x, &four, &sure, "Z").exact(voted_exact);
    add("SVMClassifierFourProbabilities", case);

    let linear = |coefficients: &[f64], labels: &[i64]| {
        vec![
            ("coefficients", reals(coefficients)),
            ("rho", reals(&[0.125])),
            ("classlabels_ints", ints(labels)),
        ]
    };
    let pair = linear(&[0.5, -1.0, 0.25, 0.75], &[4, 6]);
    let case = of(x, &pair, &[], "Y").exact(linear_exact);
    add("SVMClassifierLinearTwoLabel", case);
    let trio = linear(&[0.5, -1.0, 0.25, 0.75, 1.0, 0.5], &[4, 6, 8]);
    add("SVMClassifierLinearLabel", of(x, &trio, &[], "Y"));
    let case = of(x, &trio, &transform("SOFTMAX"), "Z");
    add("SVMClassifierLinearSOFTMAX", case);
}
