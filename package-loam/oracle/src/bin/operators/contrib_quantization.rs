//! The cases of the operators over bytes that onnxruntime defines beyond ONNX.

use loam_oracle::model::{Attr, BOOL, FLOAT, FLOAT16, INT8, INT32, INT64, UINT8, node};

use super::quantization::{below_half, byte, bytes, over, scale};
use super::{Oracle, Spec, T, count, f, float, floats, i, int64, integers, ints, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    linear(add);
    whole(add);
    binary(add);
    activations(add);
    choices(add);
    joined(add);
    products(add);
    gemms(add);
    convolutions(add);
    softmaxes(add);
    pools(add);
    integers_of_bytes(add);
    ordered(add);
}

/// `quantization::over` for one operand fed to onnxruntime's own `op`.
fn run(op: &str, fed: T, inits: &[(&str, T)], attrs: &[(&str, Attr)], out: i32) -> Spec {
    over(
        &format!("com.microsoft.{op}"),
        &[("A", fed)],
        inits,
        attrs,
        out,
    )
    .microsoft()
}

fn linear(add: &mut impl FnMut(&str, Spec)) {
    let whole = [("S", scale(0.3)), ("Z", byte(UINT8, 131))];
    let listed = [
        ("S", floats(&[3], &[0.7, 0.3, 1.9])),
        ("Z", integers(INT8, &[3], &[7, 0, -100])),
    ];
    let along = [("axis", i(1))];
    for (name, ty, inits, attrs) in [
        ("", UINT8, &whole[..], &[][..]),
        ("WithoutZeroPoint", UINT8, &whole[..1], &[]),
        ("Axis", INT8, &listed, &along),
    ] {
        add(
            &format!("ContribQuantizeLinear{name}"),
            run("QuantizeLinear", float(&[2, 3, 4]), inits, attrs, INT64),
        );
        add(
            &format!("ContribDequantizeLinear{name}"),
            run(
                "DequantizeLinear",
                bytes(ty, &[2, 3, 4]),
                inits,
                attrs,
                FLOAT,
            ),
        );
    }
}

fn whole(add: &mut impl FnMut(&str, Spec)) {
    add(
        "ContribDequantizeLinearI32",
        run(
            "DequantizeLinear",
            integers(INT32, &[3], &[110, -7, 5]),
            &[("S", scale(0.3)), ("Z", byte(INT32, 10))],
            &[],
            FLOAT,
        ),
    );
}

fn binary(add: &mut impl FnMut(&str, Spec)) {
    for op in ["QLinearAdd", "QLinearMul"] {
        let of = |ty: i32, b: &[i64], zeros: [i64; 3]| {
            let inits = [
                ("SA", scale(0.0307)),
                ("ZA", byte(ty, zeros[0])),
                ("B", bytes(ty, b)),
                ("SB", scale(0.0171)),
                ("ZB", byte(ty, zeros[1])),
                ("SY", scale(0.0413)),
                ("ZY", byte(ty, zeros[2])),
            ];
            run(op, bytes(ty, &[2, 3, 4]), &inits, &[], INT64)
        };
        add(op, of(UINT8, &[2, 3, 4], [113, 130, 118]));
        add(&format!("{op}I8"), of(INT8, &[3, 1], [-7, 12, 5]));
        // onnxruntime refuses to load a node without its zero points, so it is
        // given the 0 each defaults to.
        let mut bare = of(INT8, &[4], [0, 0, 0]);
        bare.oracle = Some(Oracle {
            inits: Some(bare.inits.clone()),
            nodes: Some(bare.nodes.clone()),
            ..Oracle::default()
        });
        bare.inits.retain(|(name, _)| !name.starts_with('Z'));
        for input in &mut bare.nodes[1].inputs {
            if input.starts_with('Z') {
                input.clear();
            }
        }
        add(&format!("{op}WithoutZeroPoints"), bare);
    }
}

fn activations(add: &mut impl FnMut(&str, Spec)) {
    let of = |op: &str, ty: i32, zeros: [i64; 2], to: f64, attrs: &[(&str, Attr)]| {
        let inits = [
            ("SA", scale(0.0307)),
            ("ZA", byte(ty, zeros[0])),
            ("SY", scale(to)),
            ("ZY", byte(ty, zeros[1])),
        ];
        run(op, bytes(ty, &[2, 3, 4]), &inits, attrs, INT64)
    };
    let sigmoid = |ty: i32, zeros: [i64; 2]| of("QLinearSigmoid", ty, zeros, 0.0039, &[]);
    add("QLinearSigmoid", sigmoid(UINT8, [113, 0]));
    add("QLinearSigmoidI8", sigmoid(INT8, [5, -128]));
    let leaky = |ty: i32, zeros: [i64; 2], to: f64, attrs: &[(&str, Attr)]| {
        of("QLinearLeakyRelu", ty, zeros, to, attrs)
    };
    let alpha = [("alpha", f(0.3))];
    add("QLinearLeakyRelu", leaky(UINT8, [113, 40], 0.0171, &alpha));
    add("QLinearLeakyReluI8", leaky(INT8, [5, -30], 0.0171, &alpha));
    add(
        "QLinearLeakyReluDefaultAlpha",
        leaky(UINT8, [213, 80], 0.0013, &[]),
    );
}

/// Int8s of at most 60 in magnitude, two of whose products by a uint8 fit the 16
/// bits onnxruntime adds them in on x86 without VNNI.
pub(super) fn small(dims: &[i64]) -> T {
    let values: Vec<i64> = (0..count(dims) as i64)
        .map(|k| (k * 37 + 11) % 121 - 60)
        .collect();
    integers(INT8, dims, &values)
}

fn products(add: &mut impl FnMut(&str, Spec)) {
    let columns = || floats(&[3], &[0.00705, 0.02, 0.001]);
    let zeros = || integers(INT8, &[3], &[4, 0, -9]);
    let bias = || floats(&[3], &[0.5, -1.0, 0.25]);
    let real = |inits: &[(&str, T)]| {
        run(
            "MatMulIntegerToFloat",
            below_half(&[2, 2, 4]),
            inits,
            &[],
            FLOAT,
        )
    };
    add(
        "MatMulIntegerToFloat",
        real(&[
            ("B", small(&[4, 3])),
            ("SA", scale(0.0066)),
            ("SB", scale(0.0171)),
        ]),
    );
    add(
        "MatMulIntegerToFloatColumns",
        real(&[
            ("B", small(&[4, 3])),
            ("SA", scale(0.0066)),
            ("SB", columns()),
            ("ZA", byte(UINT8, 53)),
            ("ZB", zeros()),
            ("D", bias()),
        ]),
    );
    // onnxruntime takes a scale for each column of `A` to be of an operand its
    // `DequantizeLinear` reads.
    let mut each = real(&[
        ("B", small(&[4, 3])),
        ("SA", floats(&[4], &[0.0066, 0.002, 0.011, 0.0043])),
        ("SB", columns()),
        ("ZA", integers(UINT8, &[4], &[53, 0, 7, 120])),
        ("ZB", zeros()),
        ("D", bias()),
    ]);
    let reals = |x: &str, scale: &str, zero: &str, y: &str, axis: i64| {
        node(
            "DequantizeLinear",
            &[x, scale, zero],
            &[y],
            &[("axis", i(axis))],
        )
    };
    each.oracle = Some(Oracle {
        nodes: Some(vec![
            each.nodes[0].clone(),
            reals("CA", "SA", "ZA", "RA", 2),
            reals("B", "SB", "ZB", "RB", 1),
            node("MatMul", &["RA", "RB"], &["P"], &[]),
            node("Add", &["P", "D"], &["Y"], &[]),
        ]),
        ..Oracle::default()
    });
    add("MatMulIntegerToFloatEachColumn", each);

    let dynamic = |inits: &[(&str, T)]| {
        // Neither the zero point nor an element lies between two bytes, where a
        // device's division decides which it is.
        let values: Vec<f64> = (0..16)
            .map(|k| f64::from(k * 7 % 13) * 0.43 - 2.1)
            .collect();
        let x = floats(&[2, 2, 4], &values);
        run("DynamicQuantizeMatMul", x, inits, &[], FLOAT)
    };
    let weight = ("B", small(&[4, 3]));
    add(
        "DynamicQuantizeMatMul",
        dynamic(&[weight.clone(), ("SB", scale(0.0171))]),
    );
    add(
        "DynamicQuantizeMatMulColumns",
        dynamic(&[weight, ("SB", columns()), ("ZB", zeros()), ("D", bias())]),
    );
}

fn gemms(add: &mut impl FnMut(&str, Spec)) {
    let columns = [
        ("SB", floats(&[3], &[0.00705, 0.02, 0.001])),
        ("ZB", integers(INT8, &[3], &[0, 0, 0])),
        ("C", integers(INT32, &[3], &[2000, -3000, 7])),
    ];
    let whole = [("SB", scale(0.0171)), ("ZB", byte(INT8, 5))];
    let of = |a: &[i64], b: &[i64], rest: &[&[(&str, T)]], attrs: &[(&str, Attr)], out: i32| {
        let left = [
            ("SA", scale(0.0066)),
            ("ZA", byte(UINT8, 53)),
            ("B", small(b)),
        ];
        let inits = [&left[..], &rest.concat()].concat();
        run("QGemm", below_half(a), &inits, attrs, out)
    };
    let to = [("SY", scale(0.0307)), ("ZY", byte(UINT8, 118))];
    let absent = [("", byte(INT32, 0))];
    add(
        "QGemmDefaults",
        of(&[2, 4], &[4, 3], &[&whole, &absent, &to], &[], INT64),
    );
    let flipped = [("transA", i(1)), ("transB", i(1)), ("alpha", f(0.5))];
    add(
        "QGemmTransposed",
        of(&[4, 2], &[3, 4], &[&columns, &to], &flipped, INT64),
    );
    add(
        "QGemmToFloat",
        of(&[2, 4], &[4, 3], &[&columns], &[], FLOAT),
    );
}

fn convolutions(add: &mut impl FnMut(&str, Spec)) {
    let of = |x: &[i64], attrs: &[(&str, Attr)]| {
        let inits = [
            ("SA", scale(0.0066)),
            ("ZA", byte(UINT8, 12)),
            ("W", bytes(UINT8, &[3, 2, 3, 3])),
            ("SW", scale(0.005)),
            ("ZW", byte(UINT8, 130)),
            ("SY", scale(0.02)),
            ("ZY", byte(UINT8, 118)),
            ("B", integers(INT32, &[3], &[20_000, -30_000, 7])),
        ];
        run("QLinearConv", bytes(UINT8, x), &inits, attrs, INT64)
    };
    let pads = ("pads", ints(&[1, 1, 1, 1]));
    add(
        "ContribQLinearConv",
        of(&[1, 2, 5, 4], std::slice::from_ref(&pads)),
    );
    add(
        "ContribQLinearConvChannelsLast",
        of(&[1, 5, 4, 2], &[pads, ("channels_last", i(1))]),
    );
}

/// `op` over uint8s of `dims`, from one scale and zero point to `to` and
/// another.
fn over_reals(op: &str, dims: &[i64], to: f64, attrs: &[(&str, Attr)]) -> Spec {
    let inits = [
        ("SA", scale(0.0307)),
        ("ZA", byte(UINT8, 113)),
        ("SY", scale(to)),
        ("ZY", byte(UINT8, 18)),
    ];
    run(op, bytes(UINT8, dims), &inits, attrs, INT64)
}

/// `case`, of `over_reals`, held to what the documentation says it is: `op` over
/// the reals its bytes stand for, quantized.
fn by_floats(mut case: Spec, op: &str, attrs: &[(&str, Attr)]) -> Spec {
    case.oracle = Some(Oracle {
        nodes: Some(vec![
            node("Cast", &["A"], &["CA"], &[to(UINT8)]),
            node("DequantizeLinear", &["CA", "SA", "ZA"], &["X"], &[]),
            node(op, &["X"], &["M"], attrs),
            node("QuantizeLinear", &["M", "SY", "ZY"], &["R"], &[]),
            node("Cast", &["R"], &["Y"], &[to(INT64)]),
        ]),
        ..Oracle::default()
    });
    case
}

fn softmaxes(add: &mut impl FnMut(&str, Spec)) {
    let of = |to: f64, attrs: &[(&str, Attr)]| over_reals("QLinearSoftmax", &[2, 3, 4], to, attrs);
    let whole = 1.0 / 256.0;
    for (name, axis, opset) in [("", -1, 13), ("Inner", 1, 13), ("Coerced", 1, 12)] {
        add(
            &format!("QLinearSoftmax{name}"),
            of(whole, &[("axis", i(axis)), ("opset", i(opset))]),
        );
    }
    for opset in [12, 13] {
        add(
            &format!("QLinearSoftmaxDefaultAxis{opset}"),
            of(whole, &[("opset", i(opset))]),
        );
    }
    // onnxruntime multiplies by the output scale's inverse rounded to an integer,
    // so it gives 1 less for the greatest elements by this scale.
    let axis = ("axis", i(-1));
    add(
        "QLinearSoftmaxScaled",
        by_floats(
            of(0.0047, &[axis.clone(), ("opset", i(13))]),
            "Softmax",
            &[axis],
        ),
    );
}

fn pools(add: &mut impl FnMut(&str, Spec)) {
    let window = [
        ("kernel_shape", ints(&[3, 2])),
        ("strides", ints(&[2, 1])),
        ("pads", ints(&[1, 0, 1, 1])),
    ];
    let mean = |dims: &[i64], more: &[(&str, Attr)]| {
        let attrs = [&window, more].concat();
        over_reals("QLinearAveragePool", dims, 0.0213, &attrs)
    };
    let last = [("channels_last", i(1))];
    add("QLinearAveragePool", mean(&[1, 2, 5, 4], &[]));
    let counted = [("count_include_pad", i(1)), ("ceil_mode", i(1))];
    for (name, attr) in [("Counted", 0), ("Ceil", 1)] {
        add(
            &format!("QLinearAveragePool{name}"),
            mean(&[1, 2, 6, 4], &counted[attr..=attr]),
        );
    }
    // With both, onnxruntime also counts what `ceil_mode` takes a window past
    // the padding, which its float `AveragePool` does not.
    add(
        "QLinearAveragePoolCountedCeil",
        by_floats(
            mean(&[1, 2, 6, 4], &counted),
            "AveragePool",
            &[&window[..], &counted].concat(),
        ),
    );
    add("QLinearAveragePoolChannelsLast", mean(&[1, 5, 4, 2], &last));
    let global = |dims: &[i64], attrs: &[(&str, Attr)]| {
        over_reals("QLinearGlobalAveragePool", dims, 0.0113, attrs)
    };
    add("QLinearGlobalAveragePool", global(&[2, 3, 5, 4], &[]));
    add(
        "QLinearGlobalAveragePoolChannelsLast",
        global(&[2, 5, 4, 3], &last),
    );
    for (name, axes, keepdims) in [("", vec![1, -1], 1), ("Dropped", vec![0], 0)] {
        let attrs = [("axes", ints(&axes)), ("keepdims", i(keepdims))];
        // onnxruntime runs no `QLinearReduceMean`.
        let case = over_reals("QLinearReduceMean", &[2, 3, 4], 0.0213, &attrs);
        add(
            &format!("QLinearReduceMean{name}"),
            by_floats(case, "ReduceMean", &attrs),
        );
    }
    for ty in [UINT8, INT8] {
        let name = if ty == INT8 {
            "NhwcMaxPoolI8"
        } else {
            "NhwcMaxPool"
        };
        let x = bytes(ty, &[1, 5, 4, 2]);
        add(name, run("NhwcMaxPool", x, &[], &window, INT64));
    }
}

fn joined(add: &mut impl FnMut(&str, Spec)) {
    let inits = [
        ("ZY", byte(UINT8, 118)),
        ("X", bytes(UINT8, &[2, 3])),
        ("SX", scale(0.0307)),
        ("ZX", byte(UINT8, 113)),
        ("B", bytes(UINT8, &[2, 1])),
        ("SB", scale(0.0171)),
        ("ZB", byte(UINT8, 130)),
    ];
    // The first operand, which is the one fed, is the output's scale.
    let to = scale(0.0413);
    add(
        "QLinearConcat",
        run("QLinearConcat", to, &inits, &[("axis", i(-1))], INT64),
    );
}

fn choices(add: &mut impl FnMut(&str, Spec)) {
    let inits = [
        ("X", bytes(UINT8, &[2, 3, 4])),
        ("SX", scale(0.0307)),
        ("ZX", byte(UINT8, 113)),
        ("B", bytes(UINT8, &[3, 1])),
        ("SB", scale(0.0171)),
        ("ZB", byte(UINT8, 130)),
        ("SY", scale(0.0413)),
        ("ZY", byte(UINT8, 118)),
    ];
    let chosen = integers(BOOL, &[2, 1, 4], &[1, 0, 0, 1, 0, 1, 1, 0]);
    add(
        "QLinearWhere",
        run("QLinearWhere", chosen, &inits, &[], INT64),
    );
}

/// The products and the sums of bytes in int32, of which onnxruntime computes
/// none on its CPU, over the bytes widened first.
fn integers_of_bytes(add: &mut impl FnMut(&str, Spec)) {
    let wide = |from: &str, to_name: &str| node("Cast", &[from], &[to_name], &[to(INT32)]);
    let zeros = [
        ("ZA", byte(UINT8, 250)),
        ("B", bytes(INT8, &[3, 1])),
        ("ZB", byte(INT8, -100)),
    ];
    let product =
        |zeros: &[(&str, T)]| run("MulInteger", bytes(UINT8, &[2, 3, 4]), zeros, &[], INT64);
    add(
        "MulInteger",
        product(&zeros).by(
            &[],
            vec![
                wide("A", "WA"),
                wide("ZA", "OA"),
                wide("B", "WB"),
                wide("ZB", "OB"),
                node("Sub", &["WA", "OA"], &["DA"], &[]),
                node("Sub", &["WB", "OB"], &["DB"], &[]),
                node("Mul", &["DA", "DB"], &["R"], &[]),
                node("Cast", &["R"], &["Y"], &[to(INT64)]),
            ],
        ),
    );
    add(
        "MulIntegerWithoutZeroPoints",
        product(&[("", byte(UINT8, 0)), zeros[1].clone()]).by(
            &[],
            vec![
                wide("A", "WA"),
                wide("B", "WB"),
                node("Mul", &["WA", "WB"], &["R"], &[]),
                node("Cast", &["R"], &["Y"], &[to(INT64)]),
            ],
        ),
    );
    for (name, axes, keepdims) in [("", vec![1, -1], 1), ("Dropped", vec![0], 0)] {
        let attrs = [("axes", ints(&axes)), ("keepdims", i(keepdims))];
        let sum = run(
            "ReduceSumInteger",
            bytes(INT8, &[2, 3, 4]),
            &[],
            &attrs,
            INT64,
        );
        // `ReduceSum` takes its axes as an operand from opset 13 on.
        let nodes = vec![
            wide("A", "WA"),
            node("ReduceSum", &["WA", "AXES"], &["R"], &attrs[1..]),
            node("Cast", &["R"], &["Y"], &[to(INT64)]),
        ];
        let axes = [("AXES", int64(&[axes.len() as i64], &axes))];
        add(&format!("ReduceSumInteger{name}"), sum.by(&axes, nodes));
    }
}

/// The operators over the layouts of cublasLt, which stay what they are.
fn ordered(add: &mut impl FnMut(&str, Spec)) {
    let zero = [("ZERO", byte(INT8, 0))];
    // Real where `S` scales it, and an int8 again where `T` does.
    let real = || {
        vec![
            node("Cast", &["A"], &["CA"], &[to(INT8)]),
            node("DequantizeLinear", &["CA", "S"], &["X"], &[]),
        ]
    };
    let whole = || {
        [
            node("QuantizeLinear", &["M", "T", "ZERO"], &["R"], &[]),
            node("Cast", &["R"], &["Y"], &[to(INT64)]),
        ]
    };
    for (name, order) in [("", 1), ("Column", 0)] {
        let orders = [("order_input", i(order)), ("order_output", i(order))];
        let scales = [("T", scale(0.013))];
        let case = run(
            "QuantizeWithOrder",
            float(&[2, 3, 4]),
            &scales,
            &orders,
            INT64,
        );
        let mut nodes = vec![node("Identity", &["A"], &["M"], &[])];
        nodes.extend(whole());
        add(&format!("QuantizeWithOrder{name}"), case.by(&zero, nodes));
    }
    for (name, element) in [("", FLOAT), ("Half", FLOAT16)] {
        let attrs = [
            ("order_input", i(1)),
            ("order_output", i(1)),
            ("to", i(i64::from(element))),
        ];
        let case = run(
            "DequantizeWithOrder",
            bytes(INT8, &[3, 4]),
            &[("S", scale(0.3))],
            &attrs,
            FLOAT,
        );
        let mut nodes = real();
        nodes.extend([
            node("Cast", &["X"], &["H"], &[to(element)]),
            node("Cast", &["H"], &["Y"], &[to(FLOAT)]),
        ]);
        add(&format!("DequantizeWithOrder{name}"), case.by(&[], nodes));
    }
    let scales = [("S", scale(0.03)), ("T", scale(0.025))];
    let mut nodes = real();
    nodes.push(node("com.microsoft.Gelu", &["X"], &["M"], &[]));
    nodes.extend(whole());
    add(
        "QOrderedGelu",
        run("QOrderedGelu", bytes(INT8, &[2, 3, 4]), &scales, &[], INT64).by(&zero, nodes),
    );
    for biased in [true, false] {
        let bias = floats(&[4], &[0.5, -0.25, 0.0, 1.0]);
        let inits = [
            scales[0].clone(),
            ("G", floats(&[4], &[1.0, -0.5, 2.0, 0.25])),
            (if biased { "B" } else { "" }, bias),
            scales[1].clone(),
        ];
        let attrs = [("axis", i(-1)), ("epsilon", f(1e-5))];
        let case = run(
            "QOrderedLayerNormalization",
            bytes(INT8, &[2, 3, 4]),
            &inits,
            &attrs,
            INT64,
        );
        let mut operands = vec!["X", "G"];
        if biased {
            operands.push("B");
        }
        let mut nodes = real();
        nodes.push(node("LayerNormalization", &operands, &["M"], &attrs));
        nodes.extend(whole());
        let name = if biased { "" } else { "WithoutBias" };
        add(
            &format!("QOrderedLayerNorm{name}"),
            case.opset(17).by(&zero, nodes),
        );
    }
}
