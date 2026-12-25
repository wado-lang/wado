//! The cases of the operators that read or write elements by index.

use loam_oracle::model::{Attr, INT64};

use super::{Elements, Named, Spec, T, Values, float, floats, i, int64, one, s};

/// A scatter's `mean` over the vector `A`, which opset 29 adds and onnxruntime
/// does not run: `output = (x + u_1 + ... + u_N) / (N + 1)`, where "Integer
/// results are rounded toward negative infinity".
fn scattered_mean_exact(_: &Spec, given: &Named) -> Values {
    let operand = |name: &str| {
        let (_, t) = given
            .iter()
            .find(|(n, _)| n == name)
            .expect("the case feeds A, I and U");
        t
    };
    let values = |name: &str| operand(name).values.as_ref().expect("the case values it");
    let length = operand("A").dims[0];
    let groups: Vec<Vec<usize>> = (0..length)
        .map(|at| {
            (0..values("I").ints().len())
                .filter(|&u| values("I").ints()[u].rem_euclid(length) == at)
                .collect()
        })
        .collect();
    let updates = values("U");
    let data = match values("A") {
        Elements::Float(a) => Elements::Float(
            a.iter()
                .zip(&groups)
                .map(|(x, g)| {
                    let sum = x + g.iter().map(|&u| updates.floats()[u]).sum::<f64>();
                    f64::from((sum / (g.len() + 1) as f64) as f32)
                })
                .collect(),
        ),
        Elements::Int(a) => Elements::Int(
            a.iter()
                .zip(&groups)
                .map(|(x, g)| {
                    let sum = x + g.iter().map(|&u| updates.ints()[u]).sum::<i64>();
                    sum.div_euclid(g.len() as i64 + 1)
                })
                .collect(),
        ),
    };
    Values {
        dims: vec![length],
        data,
    }
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    gathers(add);
    scatters(add);

    // `A` written over by the operand `U`, at the operand `W` where there is one.
    let cached = |a: T, updates: T, starts: Option<&[i64]>, attrs: &[(&str, Attr)]| {
        let mut inputs = vec![("A", a), ("U", updates)];
        if let Some(w) = starts {
            inputs.push(("W", int64(&[w.len() as i64], w)));
        }
        let names: Vec<&str> = inputs.iter().map(|(n, _)| *n).collect();
        Spec::new(&inputs, one("TensorScatter", &names, attrs)).opset(24)
    };
    let new = || floats(&[2, 2, 3], &(10..22).map(f64::from).collect::<Vec<_>>());
    add(
        "TensorScatter",
        cached(float(&[2, 5, 3]), new(), Some(&[3, 1]), &[]),
    );
    add(
        "TensorScatterFromStart",
        cached(float(&[2, 5, 3]), new(), None, &[]),
    );
    add(
        "TensorScatterCircular",
        cached(
            float(&[2, 5, 3]),
            new(),
            Some(&[4, 7]),
            &[("mode", s("circular"))],
        ),
    );
    add(
        "TensorScatterLast",
        cached(float(&[2, 2, 5]), new(), Some(&[0, 2]), &[("axis", i(-1))]),
    );

    let reversed = |a: T, lengths: &[i64], attrs: &[(&str, Attr)]| {
        Spec::new(
            &[("A", a), ("L", int64(&[lengths.len() as i64], lengths))],
            one("ReverseSequence", &["A", "L"], attrs),
        )
    };
    add(
        "ReverseSequence",
        reversed(float(&[4, 3, 2]), &[4, 1, 3], &[]),
    );
    add(
        "ReverseSequenceBatchFirst",
        reversed(
            float(&[2, 4]),
            &[2, 3],
            &[("batch_axis", i(0)), ("time_axis", i(1))],
        ),
    );
}

fn gathers(add: &mut impl FnMut(&str, Spec)) {
    // `A` indexed by the operand `I`, which the run alone knows.
    let indexed = |op: &str, a: T, indices: T, attrs: &[(&str, Attr)]| {
        Spec::new(&[("A", a), ("I", indices)], one(op, &["A", "I"], attrs))
    };
    // The indices cover less of the axes beside theirs than the data holds.
    add(
        "GatherElements",
        indexed(
            "GatherElements",
            float(&[3, 4, 3]),
            int64(&[2, 3, 2], &[0, 2, 1, 1, 2, 0, 0, -1, -3, 1, 2, 2]),
            &[],
        ),
    );
    add(
        "GatherElementsLast",
        indexed(
            "GatherElements",
            float(&[2, 4]),
            int64(&[2, 3], &[3, 0, -1, 1, 1, 2]),
            &[("axis", i(-1))],
        ),
    );
    add(
        "GatherElementsVector",
        indexed("GatherElements", float(&[5]), int64(&[3], &[4, 0, -2]), &[]),
    );
    add(
        "GatherNDElements",
        indexed(
            "GatherND",
            float(&[2, 3, 4]),
            int64(&[2, 3], &[0, 2, 3, 1, -1, 0]),
            &[],
        ),
    );
    add(
        "GatherNDSlices",
        indexed(
            "GatherND",
            float(&[2, 3, 4]),
            int64(&[2, 1, 2], &[1, 0, 0, -2]),
            &[],
        ),
    );
    add(
        "GatherNDRows",
        indexed("GatherND", float(&[3, 4]), int64(&[2, 1], &[2, -3]), &[]),
    );
    add(
        "GatherNDOneTuple",
        indexed("GatherND", float(&[3, 4]), int64(&[2], &[1, 2]), &[]),
    );
    add(
        "GatherNDBatched",
        indexed(
            "GatherND",
            float(&[2, 3, 4]),
            int64(&[2, 2, 1], &[0, 2, 1, -1]),
            &[("batch_dims", i(1))],
        ),
    );
}

#[allow(clippy::too_many_lines)]
fn scatters(add: &mut impl FnMut(&str, Spec)) {
    // `A` written over by the operand `U` at the operand `I`.
    let scattered = |op: &str, a: T, indices: T, updates: T, attrs: &[(&str, Attr)]| {
        Spec::new(
            &[("A", a), ("I", indices), ("U", updates)],
            one(op, &["A", "I", "U"], attrs),
        )
    };
    add(
        "ScatterNDElements",
        scattered(
            "ScatterND",
            float(&[2, 3, 4]),
            int64(&[2, 3], &[0, 2, 3, 1, -1, 0]),
            floats(&[2], &[10.5, -20.0]),
            &[],
        ),
    );
    add(
        "ScatterNDSlices",
        scattered(
            "ScatterND",
            float(&[2, 3, 4]),
            int64(&[2, 1, 2], &[1, 0, 0, -2]),
            float(&[2, 1, 4]),
            &[],
        ),
    );
    add(
        "ScatterNDRows",
        scattered(
            "ScatterND",
            float(&[4, 3]),
            int64(&[2, 1], &[3, -3]),
            floats(&[2, 3], &[10.0, 11.0, 12.0, 13.0, 14.0, 15.0]),
            &[],
        ),
    );
    add(
        "ScatterNDOneTuple",
        scattered(
            "ScatterND",
            float(&[3, 4]),
            int64(&[2], &[1, 2]),
            floats(&[], &[9.0]),
            &[],
        ),
    );
    add(
        "ScatterNDInt64",
        scattered(
            "ScatterND",
            int64(&[4], &[1, 2, 3, 1 << 40]),
            int64(&[2, 1], &[2, 0]),
            int64(&[2], &[-(1 << 41), 5]),
            &[],
        )
        .out(INT64),
    );
    let reduction = |by: &str| [("reduction", s(by))];
    // Two updates reach one row, which folds with both.
    let folded = |by: &str, a: T, updates: T| {
        let rows = int64(&[3, 1], &[1, 2, 1]);
        scattered("ScatterND", a, rows, updates, &reduction(by)).opset(18)
    };
    let rows = || floats(&[3, 2], &[1.5, -2.0, 0.5, 4.0, -3.0, 2.5]);
    add("ScatterNDAdd", folded("add", float(&[3, 2]), rows()));
    add("ScatterNDMul", folded("mul", float(&[3, 2]), rows()));
    add("ScatterNDMax", folded("max", float(&[3, 2]), rows()));
    add("ScatterNDMin", folded("min", float(&[3, 2]), rows()));
    add(
        "ScatterNDAddInt64",
        folded(
            "add",
            int64(&[3], &[1, 1 << 40, 3]),
            int64(&[3], &[10, -7, 1 << 41]),
        )
        .out(INT64),
    );
    add(
        "ScatterNDMeanInt64",
        folded("mean", int64(&[3], &[1, -4, 3]), int64(&[3], &[2, 4, -3]))
            .opset(29)
            .exact(scattered_mean_exact)
            .out(INT64),
    );

    add(
        "ScatterNDWhole",
        scattered(
            "ScatterND",
            float(&[2, 3]),
            int64(&[2, 0], &[]),
            float(&[2, 2, 3]),
            &reduction("add"),
        )
        .opset(18),
    );

    // The indices cover less of the axes beside theirs than the data holds.
    add(
        "ScatterElements",
        scattered(
            "ScatterElements",
            float(&[3, 4]),
            int64(&[2, 3], &[2, 0, -1, 1, -2, 0]),
            floats(&[2, 3], &[10.0, 11.0, 12.0, 13.0, 14.0, 15.0]),
            &[],
        ),
    );
    add(
        "ScatterElementsLast",
        scattered(
            "ScatterElements",
            float(&[2, 1, 4]),
            int64(&[2, 1, 2], &[3, 0, -3, 2]),
            floats(&[2, 1, 2], &[10.0, 11.0, 12.0, 13.0]),
            &[("axis", i(-1))],
        ),
    );
    add(
        "ScatterElementsAdd",
        scattered(
            "ScatterElements",
            float(&[2, 3]),
            int64(&[2, 3], &[0, 0, 1, 0, 1, 1]),
            floats(&[2, 3], &[10.0, 11.0, 12.0, 13.0, 14.0, 15.0]),
            &reduction("add"),
        )
        .opset(18),
    );
    add(
        "ScatterElementsMean",
        scattered(
            "ScatterElements",
            floats(&[4], &[1.0, 2.0, 3.0, 4.0]),
            int64(&[6], &[0, 1, 0, 1, -2, 1]),
            floats(&[6], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
            &reduction("mean"),
        )
        .opset(29)
        .exact(scattered_mean_exact),
    );
    add(
        "ScatterBefore11",
        scattered(
            "Scatter",
            float(&[2, 4]),
            int64(&[2, 2], &[1, 3, 0, 2]),
            floats(&[2, 2], &[10.0, 11.0, 12.0, 13.0]),
            &[("axis", i(1))],
        )
        .opset(9),
    );
}
