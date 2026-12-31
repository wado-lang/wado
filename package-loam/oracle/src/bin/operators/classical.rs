//! The cases of the operators of `ai.onnx.ml`: the models of classical machine
//! learning, and what prepares their features.

use loam_oracle::model::{Attr, FLOAT, INT64, node, tensor_attr};

use super::definition::{rounded, text};
use super::{Elements, Named, Spec, T, Values, f, float, floats, i, int64, ints, one, s, to};

type Attrs<'a> = &'a [(&'static str, Attr)];

fn learned(op: &str, given: &[(&str, T)], attrs: Attrs) -> Spec {
    let names: Vec<&str> = given.iter().map(|(name, _)| *name).collect();
    Spec::new(given, one(&format!("ai.onnx.ml.{op}"), &names, attrs)).learned(4)
}

pub(super) fn reals(values: &[f64]) -> Attr {
    Attr::Floats(values.to_vec())
}

/// The floats attribute `name` of the case's node.
pub(super) fn listed(c: &Spec, name: &str) -> Vec<f64> {
    match c.nodes[0].attr(name) {
        Some(Attr::Floats(v)) => v.iter().map(|v| rounded(*v, false)).collect(),
        _ => Vec::new(),
    }
}

/// The ints attribute `name` of the case's node.
pub(super) fn whole(c: &Spec, name: &str) -> Vec<i64> {
    match c.nodes[0].attr(name) {
        Some(Attr::Ints(v)) => v.clone(),
        _ => Vec::new(),
    }
}

/// What `of` makes of each row of `x`.
pub(super) fn each_row<R>(x: &T, of: impl Fn(&[f64]) -> R) -> Vec<R> {
    let values = x.fed();
    let rows = values.floats().chunks(x.dims[1] as usize);
    rows.map(of).collect()
}

/// A float output of `rows`, each as long as the others.
pub(super) fn table(rows: &[Vec<f64>]) -> Values {
    Values {
        dims: vec![rows.len() as i64, rows[0].len() as i64],
        data: Elements::Float(rows.concat().iter().map(|v| rounded(*v, false)).collect()),
    }
}

/// What the case's `post_transform` makes of the scores of one row. `PROBIT` is
/// the inverse of the normal distribution by Winitzki's approximation of the
/// inverse of `erf`, which onnxruntime computes: the documentation gives the name
/// alone.
pub(super) fn transformed(c: &Spec, scores: &[f64]) -> Vec<f64> {
    let share = |counts: &dyn Fn(f64) -> bool| {
        let sum: f64 = scores.iter().filter(|v| counts(**v)).map(|v| v.exp()).sum();
        let one = |v: &f64| if counts(*v) { v.exp() / sum } else { *v };
        scores.iter().map(one).collect()
    };
    match text(&c.nodes[0], "post_transform", "NONE") {
        "LOGISTIC" => scores.iter().map(|v| 1.0 / (1.0 + (-v).exp())).collect(),
        "SOFTMAX" => share(&|_| true),
        "SOFTMAX_ZERO" => share(&|v| v != 0.0),
        "PROBIT" => scores.iter().map(|p| probit(*p)).collect(),
        _ => scores.to_vec(),
    }
}

fn probit(p: f64) -> f64 {
    const A: f64 = 0.147;
    let x = 2.0 * p - 1.0;
    let log = (1.0 - x * x).ln();
    let v = 2.0 / (std::f64::consts::PI * A) + log / 2.0;
    std::f64::consts::SQRT_2 * x.signum() * ((v * v - log / A).sqrt() - v).sqrt()
}

/// The scores of a linear model, whose transform applies "to the regression
/// output vector" or "to the scores vector". onnxruntime leaves out all but
/// `PROBIT` where the vector holds one target, and its `PROBIT` cancels near
/// 0.5, so it sits up to 1.2e-5 from this.
fn scored_exact(c: &Spec, given: &Named) -> Values {
    let coefficients = listed(c, "coefficients");
    let intercepts = listed(c, "intercepts");
    let node = &c.nodes[0];
    let targets = match (node.attr("targets"), node.attr("classlabels_ints")) {
        (Some(Attr::Int(n)), _) => *n as usize,
        (_, Some(Attr::Ints(labels))) => labels.len(),
        _ => 1,
    };
    let width = coefficients.len() / targets;
    let score = |row: &[f64], t: usize| {
        let own = coefficients[t * width..].iter().zip(row);
        own.map(|(w, x)| w * x).sum::<f64>() + intercepts.get(t).copied().unwrap_or(0.0)
    };
    table(&each_row(&given[0].1, |row| {
        let scores: Vec<f64> = (0..targets).map(|t| score(row, t)).collect();
        transformed(c, &scores)
    }))
}

/// The output of a classifier that the case asks for, by the definition that
/// gives the scores of each row and its top class: the labels, or the scores
/// through the transform.
pub(super) fn classified(c: &Spec, labels: &str, rows: &[(Vec<f64>, usize)]) -> Values {
    if c.out == INT64 {
        let labels = whole(c, labels);
        return Values {
            dims: vec![rows.len() as i64],
            data: Elements::Int(rows.iter().map(|(_, best)| labels[*best]).collect()),
        };
    }
    let scores: Vec<_> = rows.iter().map(|(row, _)| transformed(c, row)).collect();
    table(&scores)
}

/// The index of the first of the highest `scores`.
pub(super) fn highest(scores: &[f64]) -> usize {
    let above = |best: usize, at: usize| if scores[at] > scores[best] { at } else { best };
    (0..scores.len()).fold(0, above)
}

/// `LabelEncoder` of int64 to float: "If a key is repeated, the last key takes
/// precedence". onnxruntime takes the first.
fn encoded_exact(c: &Spec, given: &Named) -> Values {
    let Some(Attr::Ints(keys)) = c.nodes[0].attr("keys_int64s") else {
        panic!("the keys are int64s")
    };
    let values = listed(c, "values_floats");
    let x = &given[0].1;
    let Elements::Int(elements) = x.fed() else {
        panic!("A is int64")
    };
    let one = |e: &i64| {
        keys.iter()
            .rposition(|k| k == e)
            .map_or(-0.0, |at| values[at])
    };
    Values {
        dims: x.dims.clone(),
        data: Elements::Float(elements.iter().map(one).collect()),
    }
}

/// `LabelEncoder` of floats to int64 before version 4: "bit-wise comparison is
/// used so even a float NaN can be mapped to a value". onnxruntime compares the
/// numbers, so it maps no NaN, and -0 as 0.
fn bits_exact(c: &Spec, given: &Named) -> Values {
    let keys = listed(c, "keys_floats");
    let values = whole(c, "values_int64s");
    let Some(Attr::Int(default)) = c.nodes[0].attr("default_int64") else {
        panic!("the case states its default")
    };
    let x = &given[0].1;
    let one = |e: &f64| {
        keys.iter()
            .rposition(|k| k.to_bits() == e.to_bits())
            .map_or(*default, |at| values[at])
    };
    Values {
        dims: x.dims.clone(),
        data: Elements::Int(x.fed().floats().iter().map(one).collect()),
    }
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let whole = int64(&[3, 4], &[1, 0, -2, 3, 0, 0, 5, 1, 2, -1, 4, 7]);
    features(add, &whole);
    models(add, &whole);
}

/// What selects, encodes or rescales features.
fn features(add: &mut impl FnMut(&str, Spec), whole: &T) {
    let x = float(&[3, 4]);
    let a = |t: &T| [("A", t.clone())];

    let at = |given: &T, columns: T| [("A", given.clone()), ("I", columns)];
    let extractor = |given: &[(&str, T)]| learned("ArrayFeatureExtractor", given, &[]);
    let columns = int64(&[2], &[3, 0]);
    add("ArrayFeatureExtractor", extractor(&at(&x, columns.clone())));
    let row = at(&float(&[4]), int64(&[1, 2], &[3, 0]));
    add("ArrayFeatureExtractorRow", extractor(&row));
    let block = at(&float(&[2, 3, 4]), int64(&[1, 3], &[1, 1, 2]));
    add("ArrayFeatureExtractorBlock", extractor(&block));
    let integers = extractor(&at(whole, columns)).out(INT64);
    add("ArrayFeatureExtractorInt64", integers);

    let threshold = [("threshold", f(0.5))];
    add("Binarizer", learned("Binarizer", &a(&x), &threshold));
    // onnxruntime reads floats alone. 0 is above the threshold.
    let threshold = [("threshold", f(-0.5))];
    let nodes = vec![
        node("Cast", &["A"], &["F"], &[to(FLOAT)]),
        node("ai.onnx.ml.Binarizer", &["F"], &["G"], &threshold),
        node("Cast", &["G"], &["Y"], &[to(INT64)]),
    ];
    let case = learned("Binarizer", &a(whole), &threshold).out(INT64);
    add("BinarizerInt64", case.by(&[], nodes));

    let two = [("A", x.clone()), ("B", float(&[3, 2]))];
    let lengths = [("inputdimensions", ints(&[4, 2]))];
    add(
        "FeatureVectorizer",
        learned("FeatureVectorizer", &two, &lengths),
    );
    let rows = [("A", int64(&[2], &[4, -1])), ("B", int64(&[3], &[7, 8, 9]))];
    let lengths = [("inputdimensions", ints(&[2, 3]))];
    add(
        "FeatureVectorizerRows",
        learned("FeatureVectorizer", &rows, &lengths),
    );

    let filled = |values: &[f64], gap: f64| {
        [
            ("imputed_value_floats", reals(values)),
            ("replaced_value_float", f(gap)),
        ]
    };
    add("Imputer", learned("Imputer", &a(&x), &filled(&[9.5], -3.0)));
    let gaps = floats(&[2, 3], &[1.0, f64::NAN, 2.0, f64::NAN, 0.0, f64::NAN]);
    add(
        "ImputerNaN",
        learned("Imputer", &a(&gaps), &filled(&[1.5, 2.5, 3.5], f64::NAN)),
    );
    let filled = [
        ("imputed_value_int64s", ints(&[10, 20, 30, 40])),
        ("replaced_value_int64", i(1)),
    ];
    add(
        "ImputerInt64",
        learned("Imputer", &a(whole), &filled).out(INT64),
    );

    encoders(add, whole);

    let rows = floats(
        &[4, 3],
        &[
            1.0, -2.0, 0.5, 0.0, 0.0, 0.0, -1.0, -4.0, -2.0, 3.0, 4.0, 0.0,
        ],
    );
    for norm in ["MAX", "L1", "L2"] {
        let norms = [("norm", s(norm))];
        add(
            &format!("Normalizer{norm}"),
            learned("Normalizer", &a(&rows), &norms),
        );
    }
    let row = int64(&[3], &[1, -2, 2]);
    add(
        "NormalizerRow",
        learned("Normalizer", &a(&row), &[("norm", s("L2"))]),
    );

    let each = [
        ("offset", reals(&[1.0, -0.5, 0.0, 2.0])),
        ("scale", reals(&[0.5, 2.0, -1.0, 0.25])),
    ];
    add("Scaler", learned("Scaler", &a(&x), &each));
    let all = [("offset", reals(&[1.0])), ("scale", reals(&[0.5]))];
    add("ScalerAll", learned("Scaler", &a(whole), &all));
}

/// What stands one value for another.
fn encoders(add: &mut impl FnMut(&str, Spec), whole: &T) {
    let a = |t: &T| [("A", t.clone())];
    let floated = [
        ("keys_int64s", ints(&[0, 5, 0, -2])),
        ("values_floats", reals(&[1.5, 2.5, 3.5, 4.5])),
    ];
    add(
        "LabelEncoder",
        learned("LabelEncoder", &a(whole), &floated).exact(encoded_exact),
    );
    let counted = [
        ("keys_int64s", ints(&[0, 5, -2])),
        ("values_int64s", ints(&[7, 8, 9])),
    ];
    add(
        "LabelEncoderInt64",
        learned("LabelEncoder", &a(whole), &counted).out(INT64),
    );
    let given = floats(&[5], &[0.5, f64::NAN, 1.0, -0.0, 2.0]);
    let named = [
        ("keys_floats", reals(&[f64::NAN, 0.5, 0.0])),
        ("values_int64s", ints(&[1, 2, 3])),
        ("default_int64", i(-7)),
    ];
    add(
        "LabelEncoderFloat",
        learned("LabelEncoder", &a(&given), &named).out(INT64),
    );
    let bits = learned("LabelEncoder", &a(&given), &named).learned(2);
    add("LabelEncoderBits", bits.out(INT64).exact(bits_exact));
    let keys: Vec<u8> = [7_i64, 0, -2]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let held = |name: &str, values: &[f32]| {
        let raw = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        tensor_attr(name, FLOAT, &[values.len() as i64], raw)
    };
    let tensors = [
        ("keys_tensor", tensor_attr("keys", INT64, &[3], keys)),
        ("values_tensor", held("values", &[0.5, 1.5, 2.5])),
        ("default_tensor", held("default", &[-9.0])),
    ];
    add(
        "LabelEncoderTensors",
        learned("LabelEncoder", &a(whole), &tensors),
    );

    let categories = [("cats_int64s", ints(&[5, 0, 3]))];
    add(
        "OneHotEncoder",
        learned("OneHotEncoder", &a(whole), &categories),
    );
    let row = floats(&[4], &[5.5, 0.0, -0.75, 3.0]);
    add(
        "OneHotEncoderFloat",
        learned("OneHotEncoder", &a(&row), &categories),
    );
    let listed = [categories[0].clone(), ("zeros", i(0))];
    let row = floats(&[2, 2], &[5.5, 0.0, 3.0, 5.0]);
    add(
        "OneHotEncoderStrict",
        learned("OneHotEncoder", &a(&row), &listed).counted(),
    );
}

fn models(add: &mut impl FnMut(&str, Spec), whole: &T) {
    let x = float(&[3, 4]);
    let given = [("A", x.clone())];
    // The scores are probabilities, which `PROBIT` reads. The last row's are 0.
    let small = [
        0.005, -0.01, 0.0025, 0.02, 0.01, 0.005, -0.0025, 0.0, 0.0, 0.0, 0.0, 0.0,
    ];
    let sums = |rows: usize, shifts: &[f64], transform: &str| {
        vec![
            ("coefficients", reals(&small[..4 * rows])),
            ("intercepts", reals(shifts)),
            ("post_transform", s(transform)),
        ]
    };
    let labels = |labels: &[i64]| ("classlabels_ints", ints(labels));
    for transform in ["NONE", "LOGISTIC", "SOFTMAX", "SOFTMAX_ZERO", "PROBIT"] {
        // 0 has no inverse, so `PROBIT` reads no score of 0.
        let last = if transform == "PROBIT" { 0.75 } else { 0.0 };
        let mut three = sums(3, &[0.5, 0.25, last], transform);
        three.push(labels(&[10, 20, 30]));
        let mut case = classifier(&given, &three, "Z");
        if transform == "PROBIT" {
            case = case.exact(scored_exact);
        }
        add(&format!("LinearClassifier{transform}"), case);
        three.pop();
        three.push(("targets", i(3)));
        let case = learned("LinearRegressor", &given, &three).exact(scored_exact);
        add(&format!("LinearRegressor{transform}"), case);
    }
    for transform in ["LOGISTIC", "SOFTMAX"] {
        let single = sums(1, &[0.5], transform);
        let case = learned("LinearRegressor", &given, &single).exact(scored_exact);
        add(&format!("LinearRegressorSingle{transform}"), case);
    }

    // The inverse is infinite at 0 and 1.
    let mut ends = sums(3, &[0.0, 1.0, 0.5], "PROBIT");
    ends[0].1 = reals(&[0.0; 12]);
    ends.push(("targets", i(3)));
    let case = learned("LinearRegressor", &given, &ends).exact(scored_exact);
    add("LinearRegressorPROBITEnds", case);
    // Far from 0.5, where the approximation's constant tells the most.
    let mut tail = sums(3, &[1e-4, 1e-3, 0.01], "PROBIT");
    tail[0].1 = reals(&[0.0; 12]);
    tail.push(("targets", i(3)));
    let case = learned("LinearRegressor", &given, &tail).exact(scored_exact);
    add("LinearRegressorPROBITTail", case);

    let binary = |transform: &str| {
        [
            ("coefficients", reals(&[0.5, -1.0, 0.25, 0.5])),
            ("intercepts", reals(&[2.0])),
            ("post_transform", s(transform)),
            labels(&[4, 6]),
        ]
    };
    for transform in ["NONE", "LOGISTIC", "SOFTMAX", "SOFTMAX_ZERO"] {
        let case = classifier(&given, &binary(transform), "Z");
        add(&format!("LinearClassifierBinary{transform}"), case);
    }
    let case = classifier(&given, &binary("NONE"), "Y");
    add("LinearClassifierBinaryLabel", case);
    let two = [0.5, -1.0, 0.25, 0.5, -0.5, 1.0, 0.5, -0.25];
    let pair = [
        ("coefficients", reals(&two)),
        ("intercepts", reals(&[0.25, 0.0])),
        ("multi_class", i(1)),
        labels(&[4, 6]),
    ];
    let whole = [("A", whole.clone())];
    add("LinearClassifierLabel", classifier(&whole, &pair, "Y"));
    add("LinearClassifierInt64", classifier(&whole, &pair, "Z"));

    let one_row = [("A", float(&[4]))];
    let plain = [("coefficients", reals(&small[..4]))];
    add(
        "LinearRegressorRow",
        learned("LinearRegressor", &one_row, &plain),
    );
    let twice = [&small[..4], &small[..4]].concat();
    let tied = [
        ("coefficients", reals(&twice)),
        ("intercepts", reals(&[0.0, 0.0])),
        labels(&[4, 6]),
    ];
    add(
        "LinearClassifierTiedLabel",
        classifier(&one_row, &tied, "Y"),
    );
    let nodes = vec![
        node("Cast", &["A"], &["F"], &[to(FLOAT)]),
        node("ai.onnx.ml.LinearRegressor", &["F"], &["Y"], &plain),
    ];
    let case = learned("LinearRegressor", &whole, &plain).by(&[], nodes);
    add("LinearRegressorInt64", case);
}

fn classifier(given: &[(&str, T)], attrs: Attrs, shown: &str) -> Spec {
    showing(learned("LinearClassifier", given, attrs), shown)
}

/// The case `c` of a classifier, whose output `shown`, as the documentation names
/// them, is the case's `Y`: the labels `Y` or the scores `Z`.
pub(super) fn showing(c: Spec, shown: &str) -> Spec {
    let (outputs, ty) = if shown == "Y" {
        (["Y", "Z"], INT64)
    } else {
        (["Z", "Y"], FLOAT)
    };
    let mut case = c.out(ty);
    case.nodes[0].outputs = outputs.map(String::from).to_vec();
    case
}
