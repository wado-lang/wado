//! The cases of the operators that resize a tensor or fill one by position.

use loam_oracle::model::{Attr, INT64};

use super::{Elements, Named, Spec, T, Values, float, floats, i, int64, ints, one, only_operand};

/// `OneHot` of depth 4 over 0 and 1: "In case 'indices' is of non-integer type,
/// the values will be casted to int64 before use", where onnxruntime matches no
/// class with a fraction.
fn cast_indices_exact(_: &Spec, given: &Named) -> Values {
    let (indices, values) = only_operand(given);
    let data = values
        .floats()
        .iter()
        .flat_map(|&at| (0..4).map(move |class| i64::from(at as i64 == class)))
        .collect();
    Values {
        dims: vec![indices.dims[0], 4],
        data: Elements::Int(data),
    }
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let resized = |a: T, shape: &[i64], attrs: &[(&str, Attr)]| {
        Spec::new(&[("A", a)], one("CenterCropPad", &["A", "S"], attrs))
            .inits(&[("S", int64(&[shape.len() as i64], shape))])
            .opset(18)
    };
    // An odd count removed and an odd one added.
    add("CenterCropPad", resized(float(&[5, 2, 3]), &[2, 5, 3], &[]));
    add(
        "CenterCropPadAxes",
        resized(float(&[2, 3, 7]), &[4, 4], &[("axes", ints(&[1, -1]))]),
    );
    add(
        "CenterCropPadInt64",
        resized(int64(&[3], &[5, 6, 7]), &[6], &[]).out(INT64),
    );

    // Indices past either end, counted from the end where negative.
    let hot = |indices: T, values: T, attrs: &[(&str, Attr)]| {
        Spec::new(&[("A", indices)], one("OneHot", &["A", "D", "V"], attrs))
            .inits(&[("D", int64(&[1], &[4])), ("V", values)])
    };
    let indices = || int64(&[2, 3], &[0, 3, -1, 4, -4, -5]);
    add("OneHot", hot(indices(), floats(&[2], &[0.5, 2.0]), &[]));
    add(
        "OneHotFirst",
        hot(indices(), floats(&[2], &[0.0, 1.0]), &[("axis", i(0))]),
    );
    add(
        "OneHotMiddleInt64",
        hot(indices(), int64(&[2], &[-1, 7]), &[("axis", i(-2))]).out(INT64),
    );
    add(
        "OneHotOfFloats",
        hot(
            floats(&[4], &[1.9, 0.0, 3.0, 2.0]),
            int64(&[2], &[0, 1]),
            &[],
        )
        .exact(cast_indices_exact)
        .out(INT64),
    );
    // "outside the range [0, depth)", so a negative index is off.
    add(
        "OneHotBefore11",
        hot(int64(&[3], &[2, 0, 4]), floats(&[2], &[0.0, 1.0]), &[]).opset(9),
    );

    let triangle = |a: T, k: Option<i64>, attrs: &[(&str, Attr)]| {
        let names: &[&str] = if k.is_some() { &["A", "K"] } else { &["A"] };
        let inits: Vec<(&str, T)> = k.iter().map(|k| ("K", int64(&[], &[*k]))).collect();
        Spec::new(&[("A", a)], one("Trilu", names, attrs))
            .inits(&inits)
            .opset(14)
    };
    let lower = [("upper", i(0))];
    add("Trilu", triangle(float(&[2, 3, 4]), None, &[]));
    add("TriluLower", triangle(float(&[4, 3]), None, &lower));
    add("TriluAbove", triangle(float(&[3, 4]), Some(2), &[]));
    add(
        "TriluLowerBelow",
        triangle(float(&[2, 4, 4]), Some(-1), &lower),
    );
    add(
        "TriluInt64",
        triangle(int64(&[2, 2], &[1, 2, 1 << 40, 4]), Some(-1), &[]).out(INT64),
    );
    // The diagonal a value the run alone knows.
    add(
        "TriluByOperand",
        Spec::new(
            &[("A", float(&[3, 3])), ("K", int64(&[], &[1]))],
            one("Trilu", &["A", "K"], &lower),
        )
        .opset(14),
    );

    let eye = |a: T, attrs: &[(&str, Attr)]| Spec::new(&[("A", a)], one("EyeLike", &["A"], attrs));
    add("EyeLike", eye(float(&[3, 4]), &[]));
    add(
        "EyeLikeAbove",
        eye(
            float(&[3, 4]),
            &[("k", i(2)), ("dtype", i(i64::from(INT64)))],
        )
        .out(INT64),
    );
    add(
        "EyeLikeBelow",
        eye(int64(&[3, 2], &[7; 6]), &[("k", i(-1))]).out(INT64),
    );
}
