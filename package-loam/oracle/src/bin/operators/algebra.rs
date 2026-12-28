//! The cases of the operators of linear algebra, and of the losses.

use loam_oracle::model::{Attr, FLOAT16, INT32, INT64, Node, node};

use super::{
    Oracle, Spec, T, f, float, floated, floats, i, int64, integers, ints, named, one, s, to,
};

/// A 4 by 4 matrix, the greatest element of each column off the diagonal.
pub(super) const PIVOTED: [f64; 16] = [
    0.5, 2.0, -1.0, 3.0, //
    4.0, 1.0, 0.5, -2.0, //
    1.0, -3.0, 2.0, 0.0, //
    2.0, 0.5, 5.0, 1.5,
];

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    einsums(add);
    einsums_in_other_elements(add);
    determinants(add);
    losses(add);
    grouped_products(add);
    stacked_gemms(add);
}

/// The `Gemm` of opset 29, by an `A` of other than two axes. onnxruntime has no
/// kernel of it, so it computes the definition.
fn stacked_gemms(add: &mut impl FnMut(&str, Spec)) {
    let run = |dims: [&[i64]; 3], attrs: &[(&str, Attr)], nodes: Vec<Node>| {
        let inputs = [
            ("A", float(dims[0])),
            ("B", float(dims[1])),
            ("C", float(dims[2])),
        ];
        let mut spec = Spec::new(&inputs, one("Gemm", &["A", "B", "C"], attrs)).opset(29);
        spec.oracle = Some(Oracle {
            inits: Some(named(&[
                ("ALPHA", floats(&[], &[0.5])),
                ("BETA", floats(&[], &[2.0])),
            ])),
            nodes: Some(nodes),
            opset: Some(13),
            ..Oracle::default()
        });
        spec
    };
    let sum = [
        node("MatMul", &["A", "B"], &["P"], &[]),
        node("Add", &["P", "C"], &["Y"], &[]),
    ];
    let transposed = vec![
        node("Transpose", &["A"], &["AT"], &[("perm", ints(&[0, 2, 1]))]),
        node("Transpose", &["B"], &["BT"], &[]),
        node("MatMul", &["AT", "BT"], &["P"], &[]),
        node("Mul", &["P", "ALPHA"], &["Q"], &[]),
        node("Mul", &["C", "BETA"], &["D"], &[]),
        node("Add", &["Q", "D"], &["Y"], &[]),
    ];
    add(
        "GemmStacked",
        run([&[2, 3, 4], &[4, 5], &[3, 1]], &[], sum.to_vec()),
    );
    let scaled = [
        ("alpha", f(0.5)),
        ("beta", f(2.0)),
        ("transA", i(1)),
        ("transB", i(1)),
    ];
    add(
        "GemmStackedTransposed",
        run([&[2, 4, 3], &[5, 4], &[2, 1, 5]], &scaled, transposed),
    );
    let row = run([&[4], &[4, 5], &[5]], &[("transA", i(1))], sum.to_vec());
    add("GemmOfVector", row);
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
                // The first is past the integers an f32 holds.
                ("A", int64(&[2, 3], &[16_777_217, -2, 3, 4, 5, -6])),
                ("B", int64(&[3, 2], &[7, 8, -9, 10, 11, 12])),
            ],
        )
        .out(INT64),
    );
    let in_half = |equation: &str, operands: &[(&str, T)]| {
        let halves: Vec<String> = operands.iter().map(|(n, _)| format!("{n}H")).collect();
        let names: Vec<&str> = halves.iter().map(String::as_str).collect();
        let mut nodes: Vec<_> = operands
            .iter()
            .zip(&names)
            .map(|((n, _), half)| node("Cast", &[n], &[half], &[to(FLOAT16)]))
            .collect();
        nodes.push(node("Einsum", &names, &["M"], &[("equation", s(equation))]));
        Spec::new(operands, floated(nodes)).opset(12)
    };
    let batches = [("A", float(&[2, 3, 4])), ("B", float(&[2, 4, 5]))];
    add("EinsumF16", in_half("bij,bjk->bik", &batches));
    // The first two multiply past the largest half.
    let past = [
        ("A", floats(&[2], &[512.0, 1.5])),
        ("B", floats(&[2], &[256.0, -2.0])),
        ("C", floats(&[2], &[0.0625, 0.5])),
    ];
    add("EinsumF16Three", in_half("i,i,i->i", &past));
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
    add("DetPivoted", det(floats(&[4, 4], &PIVOTED)));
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

/// `GroupedMatMul`, which onnxruntime does not run: 3 rows by the weights each
/// selects of 4, gathered.
fn grouped_products(add: &mut impl FnMut(&str, Spec)) {
    let transposed = ("transB", i(1));
    for (name, weights, attrs) in [
        ("GroupedMatMul", [4, 5, 2], vec![]),
        ("GroupedMatMulTransposed", [4, 2, 5], vec![transposed]),
    ] {
        let mut nodes = vec![
            node("Gather", &["W", "I"], &["G"], &[]),
            node("Unsqueeze", &["A", "U"], &["R"], &[]),
        ];
        let read = if attrs.is_empty() {
            "G"
        } else {
            nodes.push(node(
                "Transpose",
                &["G"],
                &["GT"],
                &[("perm", ints(&[0, 1, 3, 2]))],
            ));
            "GT"
        };
        nodes.extend([
            node("MatMul", &["R", read], &["P"], &[]),
            node("Squeeze", &["P", "Q"], &["S"], &[]),
            node("Gather", &["B", "I"], &["H"], &[]),
            node("Add", &["S", "H"], &["Y"], &[]),
        ]);
        let selected = int64(&[3, 2], &[3, 0, 1, 1, 0, 2]);
        let mut spec = Spec::new(
            &[
                ("A", float(&[3, 5])),
                ("W", float(&weights)),
                ("B", float(&[4, 2])),
            ],
            one("GroupedMatMul", &["A", "W", "I", "B"], &attrs),
        )
        .inits(&[("I", selected.clone())])
        .opset(29);
        spec.oracle = Some(Oracle {
            inits: Some(named(&[
                ("I", selected),
                ("U", int64(&[2], &[1, 2])),
                ("Q", int64(&[1], &[2])),
            ])),
            nodes: Some(nodes),
            opset: Some(13),
            ..Oracle::default()
        });
        add(name, spec);
    }
}
