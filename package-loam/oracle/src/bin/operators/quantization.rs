//! The cases of the operators of linear quantization.

use loam_oracle::model::{
    Attr, FLOAT, FLOAT16, INT8, INT32, INT64, Node, UINT8, node, tensor_attr,
};

use half::f16;

use super::{
    Elements, Named, Oracle, Spec, T, Values, count, float, floats, i, integers, ints, named,
    operand, s, to,
};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    quantized(add);
    quantized_in_f16(add);
    dequantized(add);
    ranged(add);
    matrix_products(add);
    convolutions(add);
}

/// A tensor of the byte element `ty`, in an order no axis repeats, over its
/// whole range.
pub(super) fn bytes(ty: i32, dims: &[i64]) -> T {
    let least = if ty == INT8 { -128 } else { 0 };
    let values: Vec<i64> = (0..count(dims) as i64)
        .map(|k| least + (k * 87 + 13) % 256)
        .collect();
    integers(ty, dims, &values)
}

/// Uint8s below 128, for a product by int8s: on x86 without VNNI, onnxruntime
/// adds two products in 16 bits, which greater ones saturate.
pub(super) fn below_half(dims: &[i64]) -> T {
    let values: Vec<i64> = (0..count(dims) as i64)
        .map(|k| (k * 87 + 13) % 128)
        .collect();
    integers(UINT8, dims, &values)
}

pub(super) fn byte(ty: i32, value: i64) -> T {
    integers(ty, &[], &[value])
}

pub(super) fn scale(value: f64) -> T {
    floats(&[], &[value])
}

/// The case of `op` over `fed` and then `inits`, an empty name of which leaves
/// an operand out. The boundary holds neither a byte, an int32 nor a half, so
/// each operand fed as one is cast to it, and the result is cast to `out`.
pub(super) fn over(
    op: &str,
    fed: &[(&str, T)],
    inits: &[(&str, T)],
    attrs: &[(&str, Attr)],
    out: i32,
) -> Spec {
    let mut inputs = Vec::new();
    let mut nodes: Vec<Node> = Vec::new();
    let mut operands: Vec<String> = Vec::new();
    for (name, t) in fed {
        let held = match t.ty {
            FLOAT | FLOAT16 => FLOAT,
            _ => INT64,
        };
        inputs.push((
            *name,
            T {
                ty: held,
                ..t.clone()
            },
        ));
        if held == t.ty {
            operands.push((*name).to_string());
        } else {
            let cast = format!("C{name}");
            nodes.push(node("Cast", &[name], &[&cast], &[to(t.ty)]));
            operands.push(cast);
        }
    }
    operands.extend(inits.iter().map(|(name, _)| (*name).to_string()));
    let names: Vec<&str> = operands.iter().map(String::as_str).collect();
    nodes.push(node(op, &names, &["R"], attrs));
    nodes.push(node("Cast", &["R"], &["Y"], &[to(out)]));
    let kept: Vec<(&str, T)> = inits
        .iter()
        .filter(|(name, _)| !name.is_empty())
        .cloned()
        .collect();
    Spec::new(&inputs, nodes).inits(&kept).out(out)
}

fn quantized(add: &mut impl FnMut(&str, Spec)) {
    let run = |x: T, inits: &[(&str, T)], attrs: &[(&str, Attr)]| {
        over("QuantizeLinear", &[("A", x)], inits, attrs, INT64)
    };
    // Halves over 1 tie, and the zero point is odd: the quotient rounds to the
    // even, and not the sum.
    let of_one = |zero: T| [("S", scale(1.0)), ("Z", zero)];
    let x = || float(&[2, 3, 4]);
    let far = floats(&[2, 3], &[1e3, -1e3, 254.4, 254.6, -1.0, 1e30]);
    add(
        "QuantizeLinear",
        run(x(), &of_one(byte(UINT8, 3)), &[]).opset(10),
    );
    add("QuantizeLinearI8", run(x(), &of_one(byte(INT8, -3)), &[]));
    let zero = tensor_attr("z", INT8, &[], vec![0xfd]);
    let mut constant = run(x(), &of_one(byte(INT8, 0))[..1], &[]);
    constant.nodes = vec![
        node("Constant", &[], &["Z"], &[("value", zero)]),
        node("QuantizeLinear", &["A", "S", "Z"], &["R"], &[]),
        node("Cast", &["R"], &["Y"], &[to(INT64)]),
    ];
    add("QuantizeLinearConstantZeroPoint", constant);
    add(
        "QuantizeLinearSaturates",
        run(far.clone(), &of_one(byte(UINT8, 1)), &[]),
    );
    add(
        "QuantizeLinearSaturatesI8",
        run(far, &of_one(byte(INT8, -1)), &[]),
    );
    add(
        "QuantizeLinearWithoutZeroPoint",
        run(
            floats(&[4], &[0.75, 3.0, -1.0, 90.0]),
            &[("S", scale(0.3))],
            &[],
        ),
    );
    add(
        "QuantizeLinearListOfOne",
        run(
            x(),
            &[
                ("S", floats(&[1], &[0.7])),
                ("Z", integers(UINT8, &[1], &[9])),
            ],
            &[],
        ),
    );
    let along = |n: i64, ty: i32| {
        [
            ("S", floats(&[n], &[0.5, 0.3, 2.0, 0.1][..n as usize])),
            ("Z", integers(ty, &[n], &[7, 0, 100, 31][..n as usize])),
        ]
    };
    add("QuantizeLinearAxis", run(x(), &along(3, UINT8), &[]));
    add(
        "QuantizeLinearAxisFromEnd",
        run(x(), &along(4, INT8), &[("axis", i(-1))]),
    );
    add(
        "QuantizeLinearOfRow",
        run(float(&[4]), &along(4, UINT8), &[("axis", i(0))]),
    );
    let blocked = [
        ("S", floats(&[2, 3], &[0.5, 0.3, 2.0, 0.1, 1.0, 0.7])),
        ("Z", integers(UINT8, &[2, 3], &[7, 0, 100, 31, 5, 60])),
    ];
    add(
        "QuantizeLinearBlocked",
        run(float(&[2, 5]), &blocked, &[("block_size", i(2))]).opset(21),
    );
    add(
        "QuantizeLinearOutputDtype",
        run(
            x(),
            &[("S", scale(0.25))],
            &[("output_dtype", i(i64::from(INT8)))],
        )
        .opset(21),
    );
}

/// `QuantizeLinear` dividing in f16.
fn quantized_in_f16(add: &mut impl FnMut(&str, Spec)) {
    let half = |t: T| T { ty: FLOAT16, ..t };
    add(
        "QuantizeLinearF16",
        over(
            "QuantizeLinear",
            &[("A", half(float(&[2, 3, 4]))), ("S", half(scale(0.3)))],
            &[("Z", byte(UINT8, 20))],
            &[],
            INT64,
        )
        .opset(19),
    );
    // 1.05 / 0.1 is a tie in f16 and not in f32. onnxruntime takes no
    // `precision`.
    add(
        "QuantizeLinearPrecision",
        over(
            "QuantizeLinear",
            &[("A", floats(&[4], &[2.5, 1.05, -0.35, 12.7]))],
            &[("S", scale(0.1)), ("Z", byte(UINT8, 20))],
            &[("precision", i(i64::from(FLOAT16)))],
            INT64,
        )
        .opset(23)
        .exact(divided_in_f16_exact),
    );
}

fn divided_in_f16_exact(_: &Spec, given: &Named) -> Values {
    let (x, values) = operand(given, "A");
    let scale = f16::from_f64(operand(given, "S").1.floats()[0]);
    let zero = operand(given, "Z").1.ints()[0];
    let data = values
        .floats()
        .iter()
        .map(|v| {
            let quotient = f16::from_f64(*v) / scale;
            (f64::from(quotient).round_ties_even() as i64 + zero).clamp(0, 255)
        })
        .collect();
    Values {
        dims: x.dims.clone(),
        data: Elements::Int(data),
    }
}

fn dequantized(add: &mut impl FnMut(&str, Spec)) {
    let run = |x: T, inits: &[(&str, T)], attrs: &[(&str, Attr)]| {
        over("DequantizeLinear", &[("A", x)], inits, attrs, FLOAT)
    };
    let of = |ty: i32| bytes(ty, &[2, 3, 4]);
    add(
        "DequantizeLinear",
        run(
            of(UINT8),
            &[("S", scale(0.3)), ("Z", byte(UINT8, 131))],
            &[],
        )
        .opset(10),
    );
    add(
        "DequantizeLinearI8",
        run(of(INT8), &[("S", scale(0.3)), ("Z", byte(INT8, -7))], &[]),
    );
    add(
        "DequantizeLinearWithoutZeroPoint",
        run(of(INT8), &[("S", scale(0.3))], &[]),
    );
    // An int32 no f32 holds is rounded to one before the product.
    let whole = integers(INT32, &[3], &[16_777_217, -2_000_000_011, 5]);
    add(
        "DequantizeLinearI32",
        run(whole, &[("S", scale(0.3)), ("Z", byte(INT32, 0))], &[]),
    );
    add(
        "DequantizeLinearAxis",
        run(
            of(UINT8),
            &[
                ("S", floats(&[3], &[0.5, 0.3, 2.0])),
                ("Z", integers(UINT8, &[3], &[7, 0, 200])),
            ],
            &[("axis", i(-2))],
        ),
    );
    add(
        "DequantizeLinearBlocked",
        run(
            bytes(INT8, &[5, 2]),
            &[
                ("S", floats(&[2, 2], &[0.5, 0.3, 2.0, 0.1])),
                ("Z", integers(INT8, &[2, 2], &[7, 0, -100, 31])),
            ],
            &[("axis", i(0)), ("block_size", i(3))],
        )
        .opset(21),
    );
    add(
        "DequantizeLinearF16",
        over(
            "DequantizeLinear",
            &[
                ("A", of(UINT8)),
                (
                    "S",
                    T {
                        ty: FLOAT16,
                        ..scale(0.3)
                    },
                ),
            ],
            &[("Z", byte(UINT8, 131))],
            &[],
            FLOAT,
        )
        .opset(19),
    );
    let mut widened = over(
        "DequantizeLinear",
        &[
            ("A", of(UINT8)),
            (
                "S",
                T {
                    ty: FLOAT16,
                    ..scale(0.3)
                },
            ),
        ],
        &[("Z", byte(UINT8, 131))],
        &[("output_dtype", i(i64::from(FLOAT)))],
        FLOAT,
    )
    .opset(23);
    widened.oracle = Some(Oracle {
        nodes: Some(vec![
            node("Cast", &["A"], &["CA"], &[to(UINT8)]),
            node("Cast", &["S"], &["H"], &[to(FLOAT16)]),
            node("Cast", &["H"], &["W"], &[to(FLOAT)]),
            node("DequantizeLinear", &["CA", "W", "Z"], &["Y"], &[]),
        ]),
        opset: Some(19),
        ..Oracle::default()
    });
    add("DequantizeLinearOutputDtype", widened);
}

/// `DynamicQuantizeLinear`, a case for each output.
fn ranged(add: &mut impl FnMut(&str, Spec)) {
    let run = |x: T, output: usize| {
        let mut outputs = ["Q", "S", "Z"];
        outputs[output] = "R";
        let out = if output == 1 { FLOAT } else { INT64 };
        Spec::new(
            &[("A", x)],
            vec![
                node("DynamicQuantizeLinear", &["A"], &outputs, &[]),
                node("Cast", &["R"], &["Y"], &[to(out)]),
            ],
        )
        .out(out)
    };
    // No quotient is near a tie, which WGSL's division may land on either side of.
    let x = floats(&[2, 3], &[0.0, 2.0, -3.0, -2.4, 1.34, 0.6]);
    add("DynamicQuantizeLinear", run(x.clone(), 0));
    add("DynamicQuantizeLinearScale", run(x.clone(), 1));
    add("DynamicQuantizeLinearZeroPoint", run(x, 2));
    // The range is widened to hold 0.
    let above = floats(&[4], &[1.0, 2.1, 1.3, 2.5]);
    let below = floats(&[4], &[-1.0, -2.1, -1.3, -2.5]);
    add("DynamicQuantizeLinearAbove", run(above, 0));
    add("DynamicQuantizeLinearBelow", run(below, 0));
    add(
        "DynamicQuantizeLinearZeros",
        run(floats(&[2], &[0.0, 0.0]), 0),
    );
    add(
        "DynamicQuantizeLinearZerosScale",
        run(floats(&[2], &[0.0, 0.0]), 1),
    );
}

fn matrix_products(add: &mut impl FnMut(&str, Spec)) {
    let run = |a: T, b: T, zeros: &[(&str, T)]| {
        over("MatMulInteger", &[("A", a), ("B", b)], zeros, &[], INT64)
    };
    let zeros = |a: T, b: T| [("ZA", a), ("ZB", b)];
    add(
        "MatMulInteger",
        run(
            bytes(UINT8, &[4, 3]),
            bytes(UINT8, &[3, 2]),
            &zeros(byte(UINT8, 12), byte(UINT8, 250)),
        ),
    );
    add(
        "MatMulIntegerWithoutZeroPoints",
        run(below_half(&[4, 3]), bytes(INT8, &[3, 2]), &[]),
    );
    add(
        "MatMulIntegerColumns",
        run(
            below_half(&[2, 4, 3]),
            bytes(INT8, &[3, 2]),
            &zeros(byte(UINT8, 12), integers(INT8, &[2], &[5, -100])),
        ),
    );
    // onnxruntime takes no zero point for each row: they are subtracted first.
    let mut rows = run(
        bytes(UINT8, &[2, 3]),
        bytes(INT8, &[3, 2]),
        &[("ZA", integers(UINT8, &[2], &[5, 100]))],
    );
    rows.oracle = Some(Oracle {
        inits: Some(named(&[("ZA", floats(&[2, 1], &[5.0, 100.0]))])),
        nodes: Some(vec![
            node("Cast", &["A"], &["FA"], &[to(FLOAT)]),
            node("Cast", &["B"], &["FB"], &[to(FLOAT)]),
            node("Sub", &["FA", "ZA"], &["DA"], &[]),
            node("MatMul", &["DA", "FB"], &["R"], &[]),
            node("Cast", &["R"], &["Y"], &[to(INT64)]),
        ]),
        ..Oracle::default()
    });
    add("MatMulIntegerRows", rows);
    add(
        "MatMulIntegerOfVectors",
        run(
            below_half(&[3]),
            bytes(INT8, &[3]),
            &[("ZA", integers(UINT8, &[1], &[5]))],
        ),
    );
    // Sums past the integers an f32 holds, computed by the digits of one
    // operand, and of both.
    let zeroed = zeros(byte(UINT8, 1), byte(UINT8, 2));
    for (name, length) in [("Long", 700), ("Longest", 6000)] {
        let near = |dims: &[i64]| {
            let values: Vec<i64> = (0..count(dims) as i64).map(|k| 255 - k % 3).collect();
            integers(UINT8, dims, &values)
        };
        add(
            &format!("MatMulInteger{name}"),
            run(near(&[2, length]), near(&[length, 1]), &zeroed),
        );
    }

    let scaled = |a: T, b: T, rest: &[(&str, T)]| {
        let mut inits = vec![("SA", scale(0.0066)), ("ZA", byte(UINT8, 113)), ("B", b)];
        inits.extend_from_slice(rest);
        over("QLinearMatMul", &[("A", a)], &inits, &[], INT64)
    };
    add(
        "QLinearMatMul",
        scaled(
            bytes(UINT8, &[2, 4]),
            bytes(UINT8, &[4, 3]),
            &[
                ("SB", scale(0.00705)),
                ("ZB", byte(UINT8, 114)),
                ("SY", scale(0.0307)),
                ("ZY", byte(UINT8, 118)),
            ],
        ),
    );
    add(
        "QLinearMatMulColumns",
        scaled(
            below_half(&[2, 2, 4]),
            bytes(INT8, &[4, 3]),
            &[
                ("SB", floats(&[3], &[0.00705, 0.02, 0.001])),
                ("ZB", integers(INT8, &[3], &[14, 0, -9])),
                ("SY", scale(0.0307)),
                ("ZY", byte(UINT8, 18)),
            ],
        ),
    );
    matrix_products_by_vectors(add);
}

/// A `QLinearMatMul` by a vector, whose scale for each row or column has an axis
/// the product lacks. onnxruntime takes neither: the operands are dequantized
/// and the product quantized.
fn matrix_products_by_vectors(add: &mut impl FnMut(&str, Spec)) {
    for (name, a, b, left, right) in [
        ("Row", vec![4], vec![4, 3], vec![], vec![1, 3]),
        ("Column", vec![3, 4], vec![4], vec![3, 1], vec![]),
    ] {
        let scales = |dims: &[i64]| floats(dims, &[0.0066, 0.02, 0.001][..count(dims)]);
        let mut case = over(
            "QLinearMatMul",
            &[("A", bytes(UINT8, &a))],
            &[
                ("SA", scales(&left)),
                ("ZA", byte(UINT8, 113)),
                ("B", bytes(UINT8, &b)),
                ("SB", scales(&right)),
                ("ZB", byte(UINT8, 114)),
                ("SY", scale(0.0307)),
                ("ZY", byte(UINT8, 118)),
            ],
            &[],
            INT64,
        );
        // A scale for each row lies along the product's one axis once it is a list.
        let scaled = |dims: &[i64]| T {
            dims: dims.iter().copied().filter(|n| *n != 1).collect(),
            ..scales(dims)
        };
        case.oracle = Some(Oracle {
            inits: Some(named(&[
                ("SA", scaled(&left)),
                ("ZA", scale(113.0)),
                ("B", bytes(UINT8, &b)),
                ("SB", scaled(&right)),
                ("ZB", scale(114.0)),
                ("SY", scale(0.0307)),
                ("ZY", byte(UINT8, 118)),
            ])),
            nodes: Some(vec![
                node("Cast", &["A"], &["FA"], &[to(FLOAT)]),
                node("Cast", &["B"], &["FB"], &[to(FLOAT)]),
                node("Sub", &["FA", "ZA"], &["DA"], &[]),
                node("Sub", &["FB", "ZB"], &["DB"], &[]),
                node("MatMul", &["DA", "DB"], &["P"], &[]),
                node("Mul", &["P", "SA"], &["PA"], &[]),
                node("Mul", &["PA", "SB"], &["PB"], &[]),
                node("QuantizeLinear", &["PB", "SY", "ZY"], &["R"], &[]),
                node("Cast", &["R"], &["Y"], &[to(INT64)]),
            ]),
            ..Oracle::default()
        });
        add(&format!("QLinearMatMulBy{name}"), case);
    }
}

fn convolutions(add: &mut impl FnMut(&str, Spec)) {
    let run = |x: T, w: T, zeros: &[(&str, T)], attrs: &[(&str, Attr)]| {
        over("ConvInteger", &[("A", x), ("W", w)], zeros, attrs, INT64)
    };
    let image = || bytes(UINT8, &[1, 2, 5, 4]);
    add(
        "ConvInteger",
        run(
            image(),
            bytes(UINT8, &[3, 2, 3, 2]),
            &[("ZA", byte(UINT8, 12)), ("ZW", byte(UINT8, 200))],
            &[("pads", ints(&[1, 0, 2, 1])), ("dilations", ints(&[2, 1]))],
        ),
    );
    add(
        "ConvIntegerWithoutZeroPoints",
        run(image(), bytes(UINT8, &[3, 2, 2, 2]), &[], &[]),
    );
    add(
        "ConvIntegerGrouped",
        run(
            image(),
            bytes(UINT8, &[4, 1, 2, 2]),
            &[("ZA", byte(UINT8, 12))],
            &[("group", i(2)), ("auto_pad", s("SAME_UPPER"))],
        ),
    );
    add(
        "ConvIntegerLong",
        run(
            bytes(UINT8, &[1, 1, 900]),
            bytes(UINT8, &[2, 1, 800]),
            &[("ZA", byte(UINT8, 12)), ("ZW", byte(UINT8, 3))],
            &[("strides", ints(&[50]))],
        ),
    );

    let scaled = |x: T, w: T, rest: &[(&str, T)], attrs: &[(&str, Attr)]| {
        let zero = byte(x.ty, 12);
        let mut inits = vec![("SA", scale(0.0066)), ("ZA", zero), ("W", w)];
        inits.extend_from_slice(rest);
        over("QLinearConv", &[("A", x)], &inits, attrs, INT64)
    };
    add(
        "QLinearConv",
        scaled(
            image(),
            bytes(UINT8, &[3, 2, 3, 3]),
            &[
                ("SW", scale(0.005)),
                ("ZW", byte(UINT8, 130)),
                ("SY", scale(0.02)),
                ("ZY", byte(UINT8, 118)),
            ],
            &[("pads", ints(&[1, 1, 1, 1]))],
        ),
    );
    add(
        "QLinearConvChannels",
        scaled(
            bytes(INT8, &[1, 2, 5, 4]),
            bytes(INT8, &[3, 2, 3, 3]),
            &[
                ("SW", floats(&[3], &[0.005, 0.01, 0.002])),
                ("ZW", integers(INT8, &[3], &[0, 0, 0])),
                ("SY", scale(0.02)),
                ("ZY", byte(INT8, -18)),
                ("B", integers(INT32, &[3], &[20_000, -30_000, 7])),
            ],
            &[],
        ),
    );
}
