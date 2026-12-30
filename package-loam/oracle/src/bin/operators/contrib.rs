//! The cases of the operators onnxruntime defines beyond ONNX that are functions
//! of the core ones.

use loam_oracle::model::{Attr, BOOL, FLOAT, FLOAT16, INT32, INT64};

use super::algebra::PIVOTED;
use super::image::SAMPLED;
use super::{
    Elements, Named, Oracle, Spec, T, Values, defined, f, float, floats, halves, i, int32, int64,
    integers, ints, node, one, operand, over_halves, s, to, without,
};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    gelus(add);
    skip_layer_norms(add);
    fused_products(add);
    sparse_products(add);
    fused_convolutions(add);
    channels_last_convolutions(add);
    finite_checks(add);
    lookups(add);
    triangles(add);
    layouts(add);
    samples(add);
    paddings(add);
    distances(add);
    dynamic_pads(add);
    masked_pools(add);
    words(add);
    inverses(add);
    embed_layer_norms(add);
}

/// The greatest element the mask M keeps in each 2 by 2 window of A, or the
/// least f32 where it keeps none.
fn masked_pool_exact(_: &Spec, given: &Named) -> Values {
    let (a, data) = operand(given, "A");
    let (_, mask) = operand(given, "M");
    let [_, _, rows, columns] = a.dims[..] else {
        panic!("A is one channel of an image")
    };
    let greatest = |row: i64, column: i64| {
        [(0, 0), (0, 1), (1, 0), (1, 1)]
            .iter()
            .map(|(r, c)| ((row + r) * columns + column + c) as usize)
            .filter(|&at| mask.ints()[at] != 0)
            .map(|at| data.floats()[at])
            .fold(f64::from(f32::MIN), f64::max)
    };
    Values {
        dims: vec![1, 1, rows - 1, columns - 1],
        data: Elements::Float(
            (0..rows - 1)
                .flat_map(|r| (0..columns - 1).map(move |c| (r, c)))
                .map(|(r, c)| greatest(r, c))
                .collect(),
        ),
    }
}

fn masked_pools(add: &mut impl FnMut(&str, Spec)) {
    let pooled = |mask: &[i64], attrs: &[(&str, Attr)]| {
        let mut all = vec![("kernel_shape", ints(&[2, 2]))];
        all.extend_from_slice(attrs);
        Spec::new(
            &[(
                "A",
                floats(
                    &[1, 1, 3, 4],
                    &[
                        1.0, 7.0, 3.0, 4.0, 9.0, 2.0, 8.0, 5.0, -6.0, -3.0, -2.0, -1.0,
                    ],
                ),
            )],
            one("com.microsoft.MaxpoolWithMask", &["A", "M"], &all),
        )
        .inits(&[("M", integers(INT32, &[1, 1, 3, 4], mask))])
        .microsoft()
    };
    add("MaskedPool", pooled(&[1; 12], &[]));
    // Each row is masked from its end, as padding on the right is.
    let ragged = [1, 1, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0];
    add("MaskedPoolMasked", pooled(&ragged, &[]));
    // onnxruntime skips the kept elements after a masked one in a row of the
    // window, so what a mask keeps would depend on the window's place.
    add(
        "MaskedPoolGaps",
        pooled(&[1, 0, 1, 1, 0, 1, 0, 1, 0, 0, 1, 1], &[]).exact(masked_pool_exact),
    );
    add(
        "MaskedPoolPadded",
        pooled(
            &ragged,
            &[("pads", ints(&[1, 1, 1, 1])), ("strides", ints(&[2, 2]))],
        ),
    );
}

fn words(add: &mut impl FnMut(&str, Spec)) {
    let embedded = |dims: &[i64], letters: &[i64], attrs: &[(&str, Attr)]| {
        Spec::new(
            &[
                (
                    "W",
                    floats(
                        &[2, 1, 2, 3],
                        &[
                            0.5, -0.25, 0.75, 0.125, 0.5, -0.5, //
                            -0.75, 0.25, 0.5, 0.375, -0.125, 0.25,
                        ],
                    ),
                ),
                ("B", floats(&[2], &[0.25, -0.5])),
                // A 0 would win where a window past the word counted.
                (
                    "C",
                    floats(
                        &[4, 3],
                        &[
                            3.0, -3.0, 3.0, //
                            0.5, 0.25, -0.5, //
                            -1.0, 0.5, 0.25, //
                            0.75, -0.25, 1.0,
                        ],
                    ),
                ),
            ],
            one(
                "com.microsoft.WordConvEmbedding",
                &["S", "W", "B", "C"],
                attrs,
            ),
        )
        .inits(&[("S", integers(INT32, dims, letters))])
        .microsoft()
    };
    add(
        "WordConv",
        embedded(&[2, 4], &[1, 2, 3, 2, 3, 1, 2, 2], &[]),
    );
    let sizes = [
        ("embedding_size", i(2)),
        ("conv_window_size", i(2)),
        ("char_embedding_size", i(3)),
    ];
    add(
        "WordConvShort",
        embedded(&[3, 4], &[1, 2, 3, 0, 1, 2, 0, 0, 3, 0, 0, 0], &sizes),
    );
    // A word is as long as it has letters, wherever the 0 is.
    add(
        "WordConvGap",
        embedded(&[2, 4], &[1, 0, 2, 0, 3, 0, 1, 2], &[]),
    );
}

/// `EmbedLayerNormalization` of two sequences of three words, whose words and
/// positions `tables` embeds. `optional` lists the operands it is given past the
/// ones it needs, and `output` names which result the case checks: the
/// normalization, 0, the mask index, 1, or the sum the normalization reads, 2.
fn embed_layer_norm(tables: [T; 2], optional: &[&str], output: usize) -> Spec {
    let given = |name: &'static str| if optional.contains(&name) { name } else { "" };
    let mut outputs = ["O", "K", "Sum"];
    if output != 1 {
        outputs[output] = "Y";
    }
    let [words, places] = tables;
    let mut fed = vec![("W", words), ("P", places)];
    let mut inits = vec![
        ("I", int32(&[2, 3], &[4, 0, 2, 1, 1, 3])),
        ("G", floats(&[4], &[1.0, -0.5, 2.0, 0.25])),
        ("E", floats(&[4], &[0.125, 0.25, -3.0, 0.0])),
    ];
    if optional.contains(&"J") {
        fed.push((
            "T",
            floats(&[2, 4], &[0.5, 1.0, -1.5, 2.0, -0.5, 0.25, 3.0, 1.0]),
        ));
        inits.push(("J", int32(&[2, 3], &[0, 1, 1, 0, 0, 1])));
    }
    if optional.contains(&"M") {
        inits.push(("M", int32(&[2, 3], &[1, 1, 0, 1, 1, 1])));
    }
    if optional.contains(&"Q") {
        inits.push(("Q", int32(&[2, 3], &[3, 1, 0, 0, 2, 2])));
    }
    let names = [
        "I",
        given("J"),
        "W",
        "P",
        given("T"),
        "G",
        "E",
        given("M"),
        given("Q"),
    ];
    let mut nodes = vec![node(
        "com.microsoft.EmbedLayerNormalization",
        &names,
        &outputs,
        &[("epsilon", f(1e-5))],
    )];
    if output == 1 {
        nodes.push(node("Cast", &["K"], &["Y"], &[to(FLOAT)]));
    }
    Spec::new(&fed, nodes).inits(&inits).microsoft()
}

fn embed_layer_norms(add: &mut impl FnMut(&str, Spec)) {
    let all = ["J", "T", "M", "Q"];
    let tables = || [float(&[5, 4]), float(&[4, 4])];
    add("EmbedLayerNorm", embed_layer_norm(tables(), &[], 0));
    add("EmbedLayerNormAll", embed_layer_norm(tables(), &all, 0));
    add("EmbedLayerNormSum", embed_layer_norm(tables(), &all, 2));
    add("EmbedLayerNormMask", embed_layer_norm(tables(), &all, 1));
    add("EmbedLayerNormNoMask", embed_layer_norm(tables(), &[], 1));
    add(
        "EmbedLayerNormHalf",
        over_halves(
            embed_layer_norm(tables(), &all, 0),
            &["W", "P", "T", "G", "E"],
        ),
    );
    // So small that the epsilon decides the deviation.
    let words: Vec<f64> = halves(20).iter().map(|v| v * 1e-6).collect();
    let tiny = [floats(&[5, 4], &words), floats(&[4, 4], &[0.0; 16])];
    add(
        "EmbedLayerNormDefaultEpsilon",
        without(embed_layer_norm(tiny, &[], 0), &["epsilon"]),
    );
}

fn inverses(add: &mut impl FnMut(&str, Spec)) {
    let inverse = |x: T| over("Inverse", vec![x], &[]);
    add("Inverse", inverse(floats(&[4, 4], &PIVOTED)));
    add(
        "InverseBatch",
        inverse(floats(
            &[2, 2, 2],
            &[1.0, 2.0, 3.0, 4.0, 0.0, 2.0, 4.0, 1.0],
        )),
    );
    add("InverseOfOne", inverse(floats(&[2, 1, 1], &[4.0, -2.5])));
}

/// One node of `op` over `fed`, named A, B and so on, as many as it is given.
fn over(op: &str, fed: Vec<T>, attrs: &[(&str, Attr)]) -> Spec {
    let names = &["A", "B", "C", "D"][..fed.len()];
    let inputs: Vec<(&str, T)> = names.iter().copied().zip(fed).collect();
    Spec::new(&inputs, one(&format!("com.microsoft.{op}"), names, attrs)).microsoft()
}

/// `SparseToDenseMatMul` by a matrix whose every third element is not 0. The
/// oracle's onnxruntime reads one only out of a feed of its own kind, so it runs
/// the product by the dense matrix.
fn sparse_products(add: &mut impl FnMut(&str, Spec)) {
    let product = |shape: &[i64], b: T, turned: bool, alpha: Option<f64>| {
        let elements: Vec<f64> = (0..shape.iter().product::<i64>())
            .map(|at| if at % 3 == 1 { (at - 5) as f64 } else { 0.0 })
            .collect();
        let mut attrs = Vec::new();
        if turned {
            attrs.extend([("transA", i(1)), ("transB", i(1))]);
        }
        if let Some(scale) = alpha {
            attrs.push(("alpha", f(scale)));
        }
        let order = [("perm", ints(if turned { &[1, 0] } else { &[0, 1] }))];
        let nodes = vec![
            node("Transpose", &["S"], &["L"], &order),
            node("Transpose", &["B"], &["R"], &order),
            node("MatMul", &["L", "R"], &["P"], &[]),
            node("Mul", &["P", "H"], &["Y"], &[]),
        ];
        let op = "com.microsoft.SparseToDenseMatMul";
        Spec::new(&[("B", b)], one(op, &["S", "B"], &attrs))
            .inits(&[("S", floats(shape, &elements))])
            .microsoft()
            .sparse("S")
            .by(&[("H", floats(&[], &[alpha.unwrap_or(1.0)]))], nodes)
    };
    add(
        "SparseToDense",
        product(&[3, 4], float(&[4, 2]), false, None),
    );
    add(
        "SparseToDenseTransposed",
        product(&[4, 3], float(&[2, 4]), true, Some(0.5)),
    );
    let case = Spec::new(
        &[("B", int64(&[3, 2], &[1, -2, 3, 4, -5, 6]))],
        one(
            "com.microsoft.SparseToDenseMatMul",
            &["S", "B"],
            &[("alpha", f(3.0))],
        ),
    );
    let nodes = vec![
        node("MatMul", &["S", "B"], &["P"], &[]),
        node("Mul", &["P", "H"], &["Y"], &[]),
    ];
    let case = case
        .inits(&[("S", int64(&[2, 3], &[0, 7, 0, -2, 0, 5]))])
        .out(INT64)
        .microsoft()
        .sparse("S")
        .by(&[("H", int64(&[], &[3]))], nodes);
    add("SparseToDenseInt64", case);
}

fn fused_products(add: &mut impl FnMut(&str, Spec)) {
    let batched = || float(&[2, 3, 4]);
    add(
        "FusedMatMul",
        over("FusedMatMul", vec![batched(), float(&[4, 2])], &[]),
    );
    let transposed = over(
        "FusedMatMul",
        vec![batched(), float(&[2, 5, 3])],
        &[("transA", i(1)), ("transB", i(1)), ("alpha", f(0.5))],
    );
    add("FusedMatMulTransposed", transposed.clone());
    add("FusedMatMulHalf", over_halves(transposed, &["A", "B"]));
    // Each operand's first axis is moved past its other batches.
    add(
        "FusedMatMulBatches",
        over(
            "FusedMatMul",
            vec![float(&[3, 2, 5, 4]), float(&[4, 2, 5, 6])],
            &[("transBatchA", i(1)), ("transBatchB", i(1))],
        ),
    );
    add(
        "FusedMatMulBatchesTransposed",
        over(
            "FusedMatMul",
            vec![float(&[4, 2, 5, 3]), float(&[2, 5, 4, 6])],
            &[("transBatchA", i(1)), ("transA", i(1))],
        ),
    );
    add(
        "TransposeMatMul",
        over(
            "TransposeMatMul",
            vec![batched(), float(&[2, 5, 4])],
            &[("transB", i(1)), ("alpha", f(-2.0))],
        ),
    );
    add(
        "TransposeMatMulDefaults",
        over("TransposeMatMul", vec![batched(), float(&[4])], &[]),
    );

    let gemm = |attrs: &[(&str, Attr)]| {
        over(
            "FusedGemm",
            vec![float(&[3, 4]), float(&[2, 4]), float(&[2])],
            &[&[("transB", i(1)), ("alpha", f(0.5))], attrs].concat(),
        )
    };
    add("FusedGemm", gemm(&[("activation", s("Relu"))]));
    add(
        "FusedGemmLeakyRelu",
        gemm(&[
            ("activation", s("LeakyRelu")),
            ("activation_alpha", f(0.25)),
        ]),
    );
    let hard_sigmoid = gemm(&[
        ("activation", s("HardSigmoid")),
        ("activation_alpha", f(0.1)),
        ("activation_beta", f(0.25)),
    ]);
    add("FusedGemmHardSigmoid", hard_sigmoid.clone());
    add("FusedGemmHalf", over_halves(hard_sigmoid, &["A", "B", "C"]));
    // onnxruntime's CPU runs no `FusedMatMulActivation`. An activation given no
    // parameter takes its operator's defaults.
    for activation in ["Tanh", "LeakyRelu", "HardSigmoid"] {
        let mut activated = over(
            "FusedMatMulActivation",
            vec![batched(), float(&[4, 2])],
            &[("activation", s(activation)), ("alpha", f(0.5))],
        );
        activated.oracle = Some(Oracle {
            nodes: Some(vec![
                node(
                    "com.microsoft.FusedMatMul",
                    &["A", "B"],
                    &["P"],
                    &[("alpha", f(0.5))],
                ),
                node(activation, &["P"], &["Y"], &[]),
            ]),
            ..Oracle::default()
        });
        add(&format!("FusedMatMul{activation}"), activated);
    }

    // Nor does it run `GemmFloat8`, whose output takes the element it names.
    for (name, half, element) in [("", false, FLOAT), ("Half", true, FLOAT16)] {
        let own = [("transA", i(1)), ("alpha", f(0.5)), ("beta", f(-1.5))];
        let named = [("activation", s("RELU")), ("dtype", i(element.into()))];
        let gemm = over(
            "GemmFloat8",
            vec![float(&[4, 3]), float(&[4, 2]), float(&[2])],
            &[&own[..], &named].concat(),
        );
        let nodes = [
            node("Gemm", &["WA", "WB", "WC"], &["P"], &own),
            node("Relu", &["P"], &["M"], &[]),
        ];
        add(
            &format!("GemmFloat8{name}"),
            defined(gemm, half, &[], &nodes),
        );
    }
}

fn fused_convolutions(add: &mut impl FnMut(&str, Spec)) {
    let conv = |sum: bool, attrs: &[(&str, Attr)]| {
        let mut fed = vec![float(&[1, 2, 5, 4]), float(&[3, 2, 3, 3]), float(&[3])];
        if sum {
            fed.push(float(&[1, 3, 5, 4]));
        }
        over(
            "FusedConv",
            fed,
            &[&[("pads", ints(&[1, 1, 1, 1]))], attrs].concat(),
        )
    };
    add("FusedConv", conv(false, &[]));
    for (name, activation, parameters) in [
        ("Relu", "Relu", vec![]),
        ("Sigmoid", "Sigmoid", vec![]),
        ("LeakyRelu", "LeakyRelu", vec![0.25]),
        ("HardSigmoid", "HardSigmoid", vec![0.1, 0.25]),
        ("Clip", "Clip", vec![-1.0, 2.0]),
    ] {
        let mut attrs = vec![("activation", s(activation))];
        if !parameters.is_empty() {
            attrs.push(("activation_params", Attr::Floats(parameters)));
        }
        add(&format!("FusedConv{name}"), conv(false, &attrs));
    }
    let sum = conv(true, &[("activation", s("Relu"))]);
    add("FusedConvSum", sum.clone());
    add(
        "FusedConvSumHalf",
        over_halves(sum.clone(), &["A", "B", "C", "D"]),
    );
    let mut unbiased = sum;
    unbiased.inputs.retain(|(name, _)| name != "C");
    unbiased.nodes[0].inputs[2].clear();
    add("FusedConvSumUnbiased", unbiased);
}

fn triangles(add: &mut impl FnMut(&str, Spec)) {
    add("ContribTrilu", over("Trilu", vec![float(&[2, 4, 3])], &[]));
    add(
        "ContribTriluLower",
        over(
            "Trilu",
            vec![float(&[4, 5]), int64(&[], &[1])],
            &[("upper", i(0))],
        ),
    );
}

fn layouts(add: &mut impl FnMut(&str, Spec)) {
    for (name, axis) in [("ExpandDims", 1), ("ExpandDimsLast", -1)] {
        add(
            name,
            Spec::new(
                &[("A", float(&[2, 3]))],
                one("com.microsoft.ExpandDims", &["A", "X"], &[]),
            )
            .inits(&[("X", integers(INT32, &[], &[axis]))])
            .microsoft(),
        );
    }
    add(
        "ContribGatherND",
        Spec::new(
            &[
                ("A", float(&[2, 3, 4])),
                ("I", int64(&[2, 1, 2], &[1, 0, 0, -2])),
            ],
            one("com.microsoft.GatherND", &["A", "I"], &[]),
        )
        .microsoft(),
    );
    let range = |bounds: &[(&str, T)]| {
        let names: Vec<&str> = bounds.iter().map(|(n, _)| *n).collect();
        Spec::new(&[], one("com.microsoft.Range", &names, &[]))
            .inits(bounds)
            .microsoft()
    };
    let whole = |n: i64| int64(&[1], &[n]);
    add(
        "ContribRange",
        range(&[("S", whole(-2)), ("L", whole(3))]).out(INT64),
    );
    add(
        "ContribRangeDefaultDelta",
        range(&[("S", floats(&[1], &[-0.5])), ("L", floats(&[1], &[2.25]))]),
    );
    add(
        "ContribRangeBack",
        range(&[
            ("S", floats(&[], &[2.0])),
            ("L", floats(&[], &[-1.25])),
            ("D", floats(&[], &[-0.75])),
        ]),
    );
    let unfolded = |attrs: &[(&str, Attr)]| over("UnfoldTensor", vec![float(&[2, 7, 3])], attrs);
    let size = ("size", i(3));
    add("UnfoldTensor", unfolded(std::slice::from_ref(&size)));
    add(
        "UnfoldTensorStep",
        unfolded(&[size, ("dim", i(1)), ("step", i(2))]),
    );
}

fn samples(add: &mut impl FnMut(&str, Spec)) {
    // Positions inside, on an edge, and past each side.
    let places = [
        -0.9, 0.3, 0.2, -0.45, 0.0, 0.0, 1.0, 1.0, -1.0, -1.0, 1.3, -0.2, -2.6, 0.7, 0.4, 3.1,
    ];
    let sampled = |attrs: &[(&str, Attr)]| {
        let fed = vec![float(&[1, 2, 3, 4]), floats(&[1, 2, 4, 2], &places)];
        over("GridSample", fed, attrs)
    };
    let aligned = ("align_corners", i(1));
    let padding = |mode: &str| ("padding_mode", s(mode));
    add("ContribGridSample", sampled(&[]));
    add(
        "ContribGridSampleNearest",
        sampled(&[("mode", s("nearest")), padding("border")]),
    );
    add(
        "ContribGridSampleCubic",
        sampled(&[("mode", s("bicubic")), padding("reflection"), aligned]).summed_within(SAMPLED),
    );

    // Inside the image and halfway between its rows, flipped, past its sides,
    // and of no size.
    let regions = [
        0.125, 0.2, 0.625, 0.9, 0.8, 1.0, 0.3, 0.0, -0.3, 0.4, 0.6, 1.4, 0.5, 0.25, 0.5, 0.25,
    ];
    let cropped = |size: &[i64], attrs: &[(&str, Attr)]| {
        let names = ["A", "R", "I", "Z"];
        Spec::new(
            &[
                ("A", float(&[2, 2, 5, 6])),
                ("R", floats(&[4, 4], &regions)),
            ],
            one("com.microsoft.CropAndResize", &names, attrs),
        )
        .inits(&[
            ("I", integers(INT32, &[4], &[0, 1, 1, 0])),
            ("Z", integers(INT32, &[2], size)),
        ])
        .microsoft()
    };
    let outside = ("extrapolation_value", f(-7.5));
    let nearest = ("mode", s("nearest"));
    add("CropAndResize", cropped(&[3, 4], &[]));
    add(
        "CropAndResizeOne",
        cropped(&[1, 3], std::slice::from_ref(&outside)),
    );
    // In f32, 21 steps of 3 / 21 pass 3, the last element.
    add(
        "CropAndResizeWhole",
        Spec::new(
            &[
                ("A", float(&[1, 1, 4, 4])),
                ("R", floats(&[1, 4], &[0.0, 0.0, 1.0, 1.0])),
            ],
            one(
                "com.microsoft.CropAndResize",
                &["A", "R", "I", "Z"],
                &[("extrapolation_value", f(-7.5))],
            ),
        )
        .inits(&[
            ("I", integers(INT32, &[1], &[0])),
            ("Z", integers(INT32, &[2], &[22, 2])),
        ])
        // onnxruntime multiplies a rounded step by 18, 1.1e-6 off.
        .summed_within(2e-6)
        .microsoft(),
    );
    add(
        "CropAndResizeNearest",
        cropped(&[3, 4], &[nearest, outside]),
    );
}

fn paddings(add: &mut impl FnMut(&str, Spec)) {
    let padded = |pads: T, value: Option<T>, attrs: &[(&str, Attr)]| {
        let mut inits = vec![("P", pads)];
        inits.extend(value.map(|v| ("V", v)));
        let names = &["A", "P", "V"][..=inits.len()];
        Spec::new(
            &[("A", float(&[3, 4]))],
            one("com.microsoft.Pad", names, attrs),
        )
        .inits(&inits)
        .microsoft()
    };
    let counts = [2, 1, 1, 3];
    add("ContribPad", padded(int64(&[4], &counts), None, &[]));
    add(
        "ContribPadValue",
        padded(
            int64(&[1, 4], &[-1, 2, 1, -2]),
            Some(floats(&[1], &[1.5])),
            &[],
        ),
    );
    add(
        "ContribPadReflect",
        padded(int64(&[1, 4], &counts), None, &[("mode", s("reflect"))]),
    );
}

fn distances(add: &mut impl FnMut(&str, Spec)) {
    for (name, metric) in [
        ("CDist", None),
        ("CDistEuclidean", Some("euclidean")),
        ("CDistSquared", Some("sqeuclidean")),
    ] {
        let fed = vec![
            float(&[3, 4]),
            floats(&[2, 4], &[0.5, -1.0, 2.0, 0.25, 1.5, 3.0, -0.5, 0.0]),
        ];
        let attrs: Vec<_> = metric.map(|m| ("metric", s(m))).into_iter().collect();
        add(name, over("CDist", fed, &attrs));
    }
}

fn dynamic_pads(add: &mut impl FnMut(&str, Spec)) {
    let transposed = |names: &[&str], attrs: &[(&str, Attr)]| {
        let fed = [
            ("A", float(&[1, 2, 3, 3])),
            ("W", float(&[2, 3, 3, 3])),
            ("B", float(&[3])),
        ];
        let fed: Vec<_> = fed.into_iter().filter(|(n, _)| names.contains(n)).collect();
        Spec::new(
            &fed,
            one("com.microsoft.ConvTransposeWithDynamicPads", names, attrs),
        )
        .inits(&[("P", int64(&[4], &[1, 0, 2, 1]))])
        .microsoft()
    };
    let strides = ("strides", ints(&[2, 2]));
    add("DynamicPadsAlone", transposed(&["A", "W", "P"], &[]));
    // onnxruntime reads the pads under `VALID` too.
    add(
        "DynamicPadsValid",
        transposed(&["A", "W", "P"], &[("auto_pad", s("VALID"))]),
    );
    add(
        "DynamicPads",
        transposed(
            &["A", "W", "P", "B"],
            &[strides, ("output_padding", ints(&[1, 0]))],
        ),
    );
}

fn gelus(add: &mut impl FnMut(&str, Spec)) {
    let of = |op: &str, attrs: &[(&str, Attr)], x: T| over(op, vec![x], attrs);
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
/// checks: the normalization, 0, its mean, 1, one over its deviation, 2, or the
/// sum it normalizes, 3.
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
    add("SkipLayerNormMean", skip_layer_norm(x(), x(), &all, 1));
    add("SkipLayerNormInverse", skip_layer_norm(x(), x(), &all, 2));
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

/// Convolutions of `[1, 5, 4, 2]` "in channels-last layout", which onnxruntime
/// computes on no CPU, by the convolution of the channels moved second.
fn channels_last_convolutions(add: &mut impl FnMut(&str, Spec)) {
    let pads = ("pads", ints(&[1, 0, 1, 1]));
    let moved = |from: &str, to: &str, order: &[i64]| {
        node("Transpose", &[from], &[to], &[("perm", ints(order))])
    };
    for (name, op, operands, half) in [
        ("NhwcConv", "NhwcConv", 2, false),
        ("NhwcConvHalf", "NhwcConv", 3, true),
        ("NhwcFusedConv", "NhwcFusedConv", 4, false),
        ("NhwcFusedConvHalf", "NhwcFusedConv", 4, true),
    ] {
        let mut fed = vec![
            float(&[1, 5, 4, 2]),
            float(&[3, 2, 3, 3]),
            float(&[3]),
            float(&[1, 5, 3, 3]),
        ];
        fed.truncate(operands);
        let mut attrs = vec![pads.clone()];
        let operand = ["X", "WB", "WC"];
        let mut nodes = vec![
            moved("WA", "X", &[0, 3, 1, 2]),
            node("Conv", &operand[..operands.min(3)], &["P"], &attrs),
            moved("P", "L", &[0, 2, 3, 1]),
        ];
        if operands == 4 {
            attrs.push(("activation", s("Relu")));
            nodes.push(node("Add", &["L", "WD"], &["S"], &[]));
            nodes.push(node("Relu", &["S"], &["M"], &[]));
        } else {
            nodes.push(node("Identity", &["L"], &["M"], &[]));
        }
        add(name, defined(over(op, fed, &attrs), half, &[], &nodes));
    }
}

/// `IsAllFinite` of 2 tensors, whether none of their elements is what `checks`
/// says it looks for.
fn finite_checks(add: &mut impl FnMut(&str, Spec)) {
    let inf = f64::INFINITY;
    let nan = f64::NAN;
    let only = |name: &'static str| [(name, i(1))];
    for (name, odd, attrs, checks) in [
        ("", 1.0, &[][..], &["IsInf", "IsNaN"][..]),
        ("Infinite", -inf, &[], &["IsInf", "IsNaN"]),
        ("NotANumber", nan, &[], &["IsInf", "IsNaN"]),
        ("InfinityOnly", inf, &only("isinf_only"), &["IsInf"]),
        (
            "InfinityOnlyNotANumber",
            nan,
            &only("isinf_only"),
            &["IsInf"],
        ),
        ("NotANumberOnly", nan, &only("isnan_only"), &["IsNaN"]),
        (
            "NotANumberOnlyInfinite",
            inf,
            &only("isnan_only"),
            &["IsNaN"],
        ),
    ] {
        let fed = [
            ("A", floats(&[2, 3], &[0.0, 1.0, -2.0, 3.0, 0.5, 4.0])),
            ("B", floats(&[2], &[odd, 0.0])),
        ];
        let op = "com.microsoft.IsAllFinite";
        let nodes = vec![
            node(op, &["A", "B"], &["R"], attrs),
            node("Cast", &["R"], &["Y"], &[to(FLOAT)]),
        ];
        let mut case = Spec::new(&fed, nodes).microsoft();
        let mut found: Vec<String> = Vec::new();
        let mut oracle = Vec::new();
        for operand in ["A", "B"] {
            for check in checks {
                let [held, count, sum] =
                    ["H", "N", "S"].map(|step| format!("{operand}{check}{step}"));
                oracle.push(node(check, &[operand], &[&held], &[]));
                oracle.push(node("Cast", &[&held], &[&count], &[to(FLOAT)]));
                oracle.push(node("ReduceSum", &[&count], &[&sum], &[("keepdims", i(0))]));
                found.push(sum);
            }
        }
        let found: Vec<&str> = found.iter().map(String::as_str).collect();
        oracle.extend([
            node("Sum", &found, &["ALL"], &[]),
            node("Cast", &["ALL"], &["ANY"], &[to(BOOL)]),
            node("Not", &["ANY"], &["R"], &[]),
            node("Cast", &["R"], &["Y"], &[to(FLOAT)]),
        ]);
        case.oracle = Some(Oracle {
            nodes: Some(oracle),
            ..Oracle::default()
        });
        add(&format!("IsAllFinite{name}"), case);
    }
}

fn lookups(add: &mut impl FnMut(&str, Spec)) {
    let ids = || int64(&[2, 2], &[4, 0, 1, 3]);
    let fed = [("A", float(&[5, 3])), ("I", ids())];
    let op = "com.microsoft.TorchEmbedding";
    let mut rows = Spec::new(&fed, one(op, &["A", "I", "PAD"], &[]))
        .inits(&[("PAD", int64(&[], &[1]))])
        .microsoft();
    rows.oracle = Some(Oracle {
        nodes: Some(one("Gather", &["A", "I"], &[])),
        ..Oracle::default()
    });
    add("TorchEmbedding", rows);
    add("SampleOp", over("SampleOp", vec![float(&[2, 3])], &[]));
}
