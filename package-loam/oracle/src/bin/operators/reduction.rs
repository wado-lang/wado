//! The cases of the operators that fold along an axis into each position, and of
//! the ones that find an extreme of integers and bools.

use loam_oracle::model::{Attr, BOOL, FLOAT, INT32, INT64};

use super::{
    Elements, Named, Spec, T, Values, float, floats, i, int64, node, one, only_operand,
    over_halves, to,
};

/// `LogCumSumExp` along the last axis, which onnxruntime does not run: "y[j] =
/// log(sum(exp(x[k]), k = 0, ..., j))", where an infinity gives itself.
fn log_cum_sum_exp_exact(c: &Spec, given: &Named) -> Values {
    let (a, values) = only_operand(given);
    let Some(&Attr::Int(-1)) = c.nodes[0].attr("axis") else {
        panic!("the case runs along the last axis")
    };
    let length = a.dims[a.dims.len() - 1] as usize;
    let fed: Vec<f64> = values
        .floats()
        .iter()
        .map(|v| f64::from(*v as f32))
        .collect();
    let mut data = Vec::new();
    for row in fed.chunks(length) {
        for end in 1..=length {
            let prefix = &row[..end];
            let greatest = prefix.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let y = if greatest.is_infinite() {
                greatest
            } else {
                greatest
                    + prefix
                        .iter()
                        .map(|v| (v - greatest).exp())
                        .sum::<f64>()
                        .ln()
            };
            data.push(f64::from(y as f32));
        }
    }
    Values {
        dims: a.dims.clone(),
        data: Elements::Float(data),
    }
}

/// The extreme of each empty row of bools, which onnxruntime refuses: "Reduction
/// over an empty set of values yields minus infinity (if supported by the
/// datatype) or the minimum value of the data type otherwise", and the maximum
/// one for `ReduceMin`.
fn extreme_of_no_bools_exact(c: &Spec, given: &Named) -> Values {
    let (a, _) = only_operand(given);
    let value = if c.nodes[1].op == "ReduceMin" {
        1.0
    } else {
        0.0
    };
    Values {
        dims: vec![a.dims[0]],
        data: Elements::Float(vec![value; a.dims[0] as usize]),
    }
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    running(add);
    extremes(add);
}

fn running(add: &mut impl FnMut(&str, Spec)) {
    let [exclusive, reverse] = [("exclusive", i(1)), ("reverse", i(1))];
    for (op, opset) in [("CumSum", 14), ("CumProd", 26)] {
        let accumulated = |a: T, axis: i64, attrs: &[(&str, Attr)]| {
            Spec::new(&[("A", a)], one(op, &["A", "X"], attrs))
                .inits(&[("X", int64(&[], &[axis]))])
                .opset(opset)
        };
        add(op, accumulated(float(&[3, 4]), 0, &[]));
        add(
            &format!("{op}Last"),
            accumulated(float(&[2, 3, 4]), -1, &[]),
        );
        add(
            &format!("{op}Exclusive"),
            accumulated(float(&[2, 3, 4]), 1, std::slice::from_ref(&exclusive)),
        );
        add(
            &format!("{op}Reverse"),
            accumulated(float(&[3, 4]), 1, std::slice::from_ref(&reverse)),
        );
        add(
            &format!("{op}ExclusiveReverse"),
            accumulated(float(&[3, 4]), 0, &[exclusive.clone(), reverse.clone()]),
        );
        add(
            &format!("{op}Int64"),
            accumulated(int64(&[2, 3], &[1, 1, 3, 1 << 40, 1, 5]), 1, &[]).out(INT64),
        );
        add(
            &format!("{op}OfHalves"),
            over_halves(accumulated(float(&[2, 3]), 1, &[]), &["A"]),
        );
    }

    let last = [("axis", i(-1))];
    let logged = |a: T| {
        Spec::new(&[("A", a)], one("LogCumSumExp", &["A"], &last))
            .opset(29)
            .exact(log_cum_sum_exp_exact)
    };
    add("LogCumSumExp", logged(float(&[2, 3, 4])));
    let inf = f64::INFINITY;
    add(
        "LogCumSumExpSpecial",
        logged(floats(
            &[4, 4],
            &[
                -200.0, -100.0, 100.0, 100.0, //
                -inf, -inf, 1.0, 1.0, //
                1.0, inf, inf, 2.0, //
                1.0, 2.0, 3.0, -inf,
            ],
        )),
    );
}

fn extremes(add: &mut impl FnMut(&str, Spec)) {
    // Neighbours an f32 rounds together, and the least i64, which negates to
    // itself.
    let far = || {
        int64(
            &[2, 4],
            &[
                1 << 40,
                (1 << 40) + 1,
                (1 << 40) + 1,
                0,
                i64::MIN,
                7,
                i64::MIN,
                7,
            ],
        )
    };
    let ties = || floats(&[2, 4], &[1.0, 3.0, 3.0, 0.0, -1.0, -2.0, -1.0, -2.0]);
    let last = ("select_last_index", i(1));
    for op in ["ArgMax", "ArgMin"] {
        let ranked = |a: T, attrs: &[(&str, Attr)]| {
            Spec::new(&[("A", a)], one(op, &["A"], attrs)).out(INT64)
        };
        add(&format!("{op}Int64"), ranked(far(), &[("axis", i(1))]));
        add(
            &format!("{op}Last"),
            ranked(ties(), &[("axis", i(-1)), last.clone()]),
        );
        add(
            &format!("{op}LastInt32Dropped"),
            Spec::new(
                &[("A", float(&[3, 4]))],
                vec![
                    node("Cast", &["A"], &["I"], &[to(INT32)]),
                    node(op, &["I"], &["Y"], &[("keepdims", i(0)), last.clone()]),
                ],
            )
            .out(INT64),
        );
    }
    for op in ["ReduceMax", "ReduceMin"] {
        let of_bools = |a: T| {
            Spec::new(
                &[("A", a)],
                vec![
                    node("Cast", &["A"], &["B"], &[to(BOOL)]),
                    node(op, &["B", "X"], &["R"], &[("keepdims", i(0))]),
                    node("Cast", &["R"], &["Y"], &[to(FLOAT)]),
                ],
            )
            .inits(&[("X", int64(&[1], &[1]))])
            .opset(20)
        };
        add(
            &format!("{op}OfBools"),
            of_bools(floats(&[2, 3], &[0.0, 1.0, 0.0, 1.0, 1.0, 1.0])),
        );
        add(
            &format!("{op}OfNoBools"),
            of_bools(floats(&[2, 0], &[])).exact(extreme_of_no_bools_exact),
        );
    }
}
