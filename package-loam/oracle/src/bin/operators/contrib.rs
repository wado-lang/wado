//! The cases of the operators onnxruntime defines beyond ONNX that are functions
//! of the core ones.

use loam_oracle::model::Attr;

use super::{Spec, T, f, float, floats, node, one, over_halves, without};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    gelus(add);
    skip_layer_norms(add);
}

fn gelus(add: &mut impl FnMut(&str, Spec)) {
    let of = |op: &str, attrs: &[(&str, Attr)], x: T| {
        let nodes = one(&format!("com.microsoft.{op}"), &["A"], attrs);
        Spec::new(&[("A", x)], nodes).microsoft()
    };
    let biased = |op: &str| {
        let nodes = one(&format!("com.microsoft.{op}"), &["A", "B"], &[]);
        Spec::new(&[("A", float(&[2, 3]))], nodes)
            .inits(&[("B", floats(&[3], &[0.5, -1.0, 0.25]))])
            .microsoft()
    };
    let x = || float(&[2, 3]);
    // Where `erf` or `tanh` nears -1, and where the cube passes a half's range.
    // At -3.5 onnxruntime's `erf` is off by more than a device is held to.
    let half = |op: &str| {
        let far = floats(&[2, 3], &[-4.0, -4.5, -5.0, 3.0, 48.0, -48.0]);
        over_halves(of(op, &[], far), &["A"])
    };
    add("ContribGelu", of("Gelu", &[], x()));
    add("ContribGeluHalf", half("Gelu"));
    add("BiasGelu", biased("BiasGelu"));
    add("FastGelu", of("FastGelu", &[], x()));
    add("FastGeluBias", biased("FastGelu"));
    add("FastGeluHalf", half("FastGelu"));
    add("QuickGelu", of("QuickGelu", &[("alpha", f(0.75))], x()));
    add("QuickGeluDefaultAlpha", of("QuickGelu", &[], x()));
}

/// `SkipLayerNormalization` of A and its skip B, scaled by G, with a shift E and
/// a bias D where `optional` lists them. `output` names which result the case
/// checks: the normalization, 0, or the sum it normalizes, 3.
fn skip_layer_norm(a: T, skip: T, optional: &[&str], output: usize) -> Spec {
    let given = |name: &'static str| if optional.contains(&name) { name } else { "" };
    let mut outputs = ["O", "", "", "Sum"];
    outputs[output] = "Y";
    let inits: Vec<(&str, T)> = [
        ("G", floats(&[3], &[1.0, -0.5, 2.0])),
        ("E", floats(&[3], &[0.1, 0.2, -3.0])),
        ("D", floats(&[3], &[0.5, -1.0, 0.25])),
    ]
    .into_iter()
    .filter(|(name, _)| *name == "G" || optional.contains(name))
    .collect();
    Spec::new(
        &[("A", a), ("B", skip)],
        vec![node(
            "com.microsoft.SkipLayerNormalization",
            &["A", "B", "G", given("E"), given("D")],
            &outputs,
            &[("epsilon", f(1e-5))],
        )],
    )
    .inits(&inits)
    .opset(17)
    .microsoft()
}

fn skip_layer_norms(add: &mut impl FnMut(&str, Spec)) {
    let x = || float(&[2, 2, 3]);
    let all = ["E", "D"];
    add("SkipLayerNorm", skip_layer_norm(x(), x(), &[], 0));
    add("SkipLayerNormShifted", skip_layer_norm(x(), x(), &all, 0));
    add("SkipLayerNormSum", skip_layer_norm(x(), x(), &all, 3));
    // "or (1, sequence_length, hidden_size) or (sequence_length, hidden_size)".
    for (name, dims) in [("OneSkip", vec![1, 2, 3]), ("MatrixSkip", vec![2, 3])] {
        add(
            &format!("SkipLayerNorm{name}"),
            skip_layer_norm(x(), float(&dims), &["E"], 0),
        );
    }
    let tiny = floats(&[1, 2, 3], &[1e-6, 2e-6, -1e-6, -2e-6, 3e-6, 1e-6]);
    let zeros = floats(&[1, 2, 3], &[0.0; 6]);
    add(
        "SkipLayerNormDefaultEpsilon",
        without(skip_layer_norm(tiny, zeros, &[], 0), &["epsilon"]),
    );
    // Sums past a half's range, which the normalization reads in f32 and the
    // fourth output rounds to a half.
    let far = || floats(&[1, 2, 3], &[6e4, 1.0, 2.0, 3.0, -6e4, 1.0]);
    for (name, output) in [("SkipLayerNormHalf", 0), ("SkipLayerNormHalfSum", 3)] {
        add(
            name,
            over_halves(
                skip_layer_norm(far(), far(), &all, output),
                &["A", "B", "G", "E", "D"],
            ),
        );
    }
}
