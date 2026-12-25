//! The cases of the operators of linear algebra, and of the losses.

use loam_oracle::model::{Attr, FLOAT16, INT32, INT64, node};

use super::{Spec, T, float, floated, floats, i, int64, integers, one, s, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    einsums(add);
    einsums_in_other_elements(add);
    determinants(add);
    losses(add);
}

fn einsum(equation: &str, operands: &[(&str, T)]) -> Spec {
    let names: Vec<&str> = operands.iter().map(|(n, _)| *n).collect();
    Spec::new(
        operands,
        one("Einsum", &names, &[("equation", s(equation))]),
    )
    .opset(12)
}

fn einsums(add: &mut impl FnMut(&str, Spec)) {
    let [a, b] = [float(&[2, 3]), float(&[3, 4])];
    let square = float(&[3, 3]);
    let batches = [("A", float(&[2, 3, 4])), ("B", float(&[2, 4, 5]))];
    let run = |name: &str, equation: &str, operands: &[(&str, T)]| {
        (format!("Einsum{name}"), einsum(equation, operands))
    };
    let of_one = |x: &T| [("A", x.clone())];
    let cases = [
        run("", "ij,jk->ik", &[("A", a.clone()), ("B", b.clone())]),
        run("Implicit", "ba", &of_one(&a)),
        run(
            "ImplicitProduct",
            "ij,jk",
            &[("A", a.clone()), ("B", b.clone())],
        ),
        run("Sum", "ij->", &of_one(&a)),
        run("Diagonal", "ii->i", &of_one(&square)),
        run("Trace", "ii", &of_one(&square)),
        run("DiagonalBatch", "...ii->...i", &of_one(&float(&[2, 3, 3]))),
        run("DiagonalTwice", "iijj->ji", &of_one(&float(&[2, 2, 3, 3]))),
        run("Batch", "bij,bjk->bik", &batches),
        run("Ellipsis", "...ij,...jk->...ik", &batches),
        run("EllipsisImplicit", "...ij,...jk", &batches),
        run(
            "EllipsisBroadcast",
            "...ij,...jk->...ik",
            &[("A", float(&[1, 3, 4])), ("B", float(&[2, 4, 5]))],
        ),
        run("SumEach", "bij,bjk->k", &batches),
        run(
            "Outer",
            "i,j->ji",
            &[("A", float(&[3])), ("B", float(&[4]))],
        ),
        run("Dot", "i,i", &[("A", float(&[5])), ("B", float(&[5]))]),
        run(
            "Elementwise",
            "ij, ji -> ij",
            &[("A", a.clone()), ("B", float(&[3, 2]))],
        ),
        run(
            "Contraction",
            "abcd,cedf->bfea",
            &[("A", float(&[2, 3, 2, 3])), ("B", float(&[2, 4, 3, 2]))],
        ),
        run(
            "Three",
            "ij,jk,kl->il",
            &[("A", a), ("B", b), ("C", float(&[4, 2]))],
        ),
        run(
            "Bilinear",
            "bi,ijk,bk->bj",
            &[
                ("A", float(&[2, 3])),
                ("B", float(&[3, 4, 2])),
                ("C", float(&[2, 2])),
            ],
        ),
    ];
    for (name, spec) in cases {
        add(&name, spec);
    }
}

fn einsums_in_other_elements(add: &mut impl FnMut(&str, Spec)) {
    add(
        "EinsumI64",
        einsum(
            "ij,jk->ik",
            &[
                ("A", int64(&[2, 3], &[1, -2, 3, 4, 5, -6])),
                ("B", int64(&[3, 2], &[7, 8, -9, 10, 11, 12])),
            ],
        )
        .out(INT64),
    );
    let half =
        |name: &'static str, back: &'static str| node("Cast", &[name], &[back], &[to(FLOAT16)]);
    add(
        "EinsumF16",
        Spec::new(
            &[("A", float(&[2, 3, 4])), ("B", float(&[2, 4, 5]))],
            floated(vec![
                half("A", "AH"),
                half("B", "BH"),
                node(
                    "Einsum",
                    &["AH", "BH"],
                    &["M"],
                    &[("equation", s("bij,bjk->bik"))],
                ),
            ]),
        )
        .opset(12),
    );
    // The first two multiply past the largest half.
    add(
        "EinsumF16Three",
        Spec::new(
            &[
                ("A", floats(&[2], &[512.0, 1.5])),
                ("B", floats(&[2], &[256.0, -2.0])),
                ("C", floats(&[2], &[0.0625, 0.5])),
            ],
            floated(vec![
                half("A", "AH"),
                half("B", "BH"),
                half("C", "CH"),
                node(
                    "Einsum",
                    &["AH", "BH", "CH"],
                    &["M"],
                    &[("equation", s("i,i,i->i"))],
                ),
            ]),
        )
        .opset(12),
    );
}

fn determinants(add: &mut impl FnMut(&str, Spec)) {
    let det = |a: T| Spec::new(&[("A", a)], one("Det", &["A"], &[])).opset(11);
    let batch = [
        1.0, 2.0, 3.0, 4.0, //
        0.0, 2.0, 3.0, 1.0, //
        2.0, 4.0, 1.0, 2.0,
    ];
    add("Det", det(floats(&[2, 2], &[0.0, 1.0, 2.0, 3.0])));
    add("DetBatch", det(floats(&[3, 2, 2], &batch)));
    add("DetOfOne", det(floats(&[2, 1, 1], &[3.0, -2.5])));
    // The greatest element of each column is off the diagonal.
    let pivoted = [
        0.5, 2.0, -1.0, 3.0, //
        4.0, 1.0, 0.5, -2.0, //
        1.0, -3.0, 2.0, 0.0, //
        2.0, 0.5, 5.0, 1.5,
    ];
    add("DetPivoted", det(floats(&[4, 4], &pivoted)));
    add(
        "DetSingular",
        det(floats(
            &[3, 3],
            &[0.0, 1.0, 2.0, 0.0, 3.0, 4.0, 0.0, 5.0, 6.0],
        )),
    );
}

fn losses(add: &mut impl FnMut(&str, Spec)) {
    let labels = int64(&[2, 2], &[2, 0, 1, 2]);
    let weights = [0.25, 2.0, 1.5];
    let losing = |op: &str, target: T, weighed: bool, attrs: &[(&str, Attr)]| {
        let names: &[&str] = if weighed {
            &["A", "L", "W"]
        } else {
            &["A", "L"]
        };
        let mut inits = vec![("L", target)];
        if weighed {
            inits.push(("W", floats(&[3], &weights)));
        }
        Spec::new(&[("A", float(&[2, 3, 2]))], one(op, names, attrs))
            .inits(&inits)
            .opset(13)
    };
    let reduced = |by: &str| ("reduction", s(by));
    let ignoring = |label: i64| ("ignore_index", i(label));
    for op in ["NegativeLogLikelihoodLoss", "SoftmaxCrossEntropyLoss"] {
        add(op, losing(op, labels.clone(), false, &[]));
        add(
            &format!("{op}Weighed"),
            losing(op, labels.clone(), true, &[]),
        );
        for (name, by) in [("Sum", "sum"), ("None", "none")] {
            add(
                &format!("{op}{name}"),
                losing(op, labels.clone(), true, &[reduced(by)]),
            );
        }
        add(
            &format!("{op}Ignoring"),
            losing(op, labels.clone(), true, &[ignoring(0)]),
        );
        add(
            &format!("{op}IgnoringUnweighed"),
            losing(op, labels.clone(), false, &[ignoring(2)]),
        );
        // The label ignored is no class.
        add(
            &format!("{op}IgnoringNoClass"),
            losing(
                op,
                int64(&[2, 2], &[2, -1, 1, 2]),
                false,
                &[ignoring(-1), reduced("none")],
            ),
        );
        add(
            &format!("{op}I32"),
            losing(op, integers(INT32, &[2, 2], &[2, 0, 1, 2]), false, &[]),
        );
        add(
            &format!("{op}OfRow"),
            Spec::new(&[("A", float(&[3, 4]))], one(op, &["A", "L"], &[]))
                .inits(&[("L", int64(&[3], &[3, 0, 2]))])
                .opset(13),
        );
        // The first class is masked out of the row whose label is ignored.
        let masked = [f64::NEG_INFINITY, 1.0, 2.0, 0.5, 1.0, 2.0];
        add(
            &format!("{op}IgnoringMasked"),
            Spec::new(
                &[("A", floats(&[2, 3], &masked))],
                one(op, &["A", "L"], &[ignoring(-1)]),
            )
            .inits(&[("L", int64(&[2], &[-1, 2]))])
            .opset(13),
        );
    }
    let scores = |outputs: &[&str]| {
        Spec::new(
            &[("A", float(&[2, 3, 2]))],
            vec![node("SoftmaxCrossEntropyLoss", &["A", "L"], outputs, &[])],
        )
        .inits(&[("L", labels.clone())])
        .opset(13)
    };
    add("SoftmaxCrossEntropyLossLogProb", scores(&["P", "Y"]));
}
