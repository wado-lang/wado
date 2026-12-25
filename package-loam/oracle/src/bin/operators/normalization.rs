//! The cases of the operators that normalize over neighbouring channels.

use loam_oracle::model::Attr;

use super::{Elements, Named, Spec, Values, f, float, i, one, only_operand, over_halves};

/// `LRN` of size 4, alpha 0.5, beta 0.5 and bias 2, which onnxruntime refuses
/// for its even size.
fn even_region_exact(_: &Spec, given: &Named) -> Values {
    let (a, values) = only_operand(given);
    let [batches, channels, length] = a.dims[..] else {
        panic!("the case feeds one spatial axis")
    };
    let at = |n: i64, c: i64, x: i64| values.floats()[((n * channels + c) * length + x) as usize];
    let mut data = Vec::new();
    for n in 0..batches {
        for c in 0..channels {
            for x in 0..length {
                let region = (c - 1).max(0)..=(c + 2).min(channels - 1);
                let squares: f64 = region.map(|i| at(n, i, x).powi(2)).sum();
                let scale = (0.5 / 4.0f64).mul_add(squares, 2.0).sqrt();
                data.push(f64::from((at(n, c, x) / scale) as f32));
            }
        }
    }
    Values {
        dims: a.dims.clone(),
        data: Elements::Float(data),
    }
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let local = |dims: &[i64], attrs: &[(&str, Attr)]| {
        Spec::new(&[("A", float(dims))], one("LRN", &["A"], attrs))
    };
    // An even size reads one channel more after the element's own than before.
    add(
        "LRNEven",
        local(
            &[2, 5, 3],
            &[
                ("size", i(4)),
                ("alpha", f(0.5)),
                ("beta", f(0.5)),
                ("bias", f(2.0)),
            ],
        )
        .exact(even_region_exact),
    );
    // onnxruntime runs an image of two spatial axes alone.
    let image = [2, 5, 2, 3];
    add("LRN", local(&image, &[("size", i(3))]));
    add(
        "LRNOfHalves",
        over_halves(local(&image, &[("size", i(3)), ("alpha", f(0.25))]), &["A"]),
    );
}
