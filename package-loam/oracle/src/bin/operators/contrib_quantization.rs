//! The cases of the operators over bytes that onnxruntime defines beyond ONNX.

use loam_oracle::model::{Attr, BOOL, FLOAT, INT8, INT32, INT64, UINT8};

use super::quantization::{below_half, byte, bytes, over, scale};
use super::{Oracle, Spec, T, count, f, float, floats, i, integers, ints};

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
fn small(dims: &[i64]) -> T {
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
