//! The cases of the operators over 16-bit and unsigned integers. onnxruntime
//! computes few of them in those types, so most cases run over int64s, whose
//! result is cast to the type and so wraps to it.

use loam_oracle::model::{
    Attr, FLOAT, FLOAT16, INT8, INT16, INT32, INT64, Node, UINT8, UINT16, UINT32, node,
};

use super::quantization::{byte, bytes, over, scale};
use super::{Spec, T, f, float, floats, i, int64, integers, ints, named, s, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    arithmetic(add);
    casts(add);
    float_kernels(add);
    matrices(add);
    products(add);
    quantized(add);
    sums(add);
}

/// `op` over `fed`, int64s each held as an integer type first, and its result as
/// an int64. onnxruntime computes over the held values in int64, and casts what
/// it computes to `result`.
fn held(op: &str, fed: &[(&str, i32, T)], attrs: &[(&str, Attr)], result: i32) -> Spec {
    let cast = |from: &str, into: &str, ty: i32| node("Cast", &[from], &[into], &[to(ty)]);
    let names: Vec<String> = fed.iter().map(|(name, ..)| format!("H{name}")).collect();
    let wide: Vec<String> = fed.iter().map(|(name, ..)| format!("W{name}")).collect();
    let casts: Vec<Node> = fed
        .iter()
        .zip(&names)
        .map(|((name, ty, _), held)| cast(name, held, *ty))
        .collect();
    let of = |operands: &[String], op: &str, output: &str| {
        let operands: Vec<&str> = operands.iter().map(String::as_str).collect();
        node(op, &operands, &[output], attrs)
    };
    let mut own = casts.clone();
    own.extend([of(&names, op, "R"), cast("R", "Y", INT64)]);
    let mut widened = casts;
    widened.extend(names.iter().zip(&wide).map(|(h, w)| cast(h, w, INT64)));
    let computed = match op {
        "com.microsoft.MatMulInteger16" => "MatMul",
        other => other,
    };
    widened.extend([
        of(&wide, computed, "R"),
        cast("R", "RT", result),
        cast("RT", "Y", INT64),
    ]);
    let inputs: Vec<(&str, T)> = fed.iter().map(|(name, _, t)| (*name, t.clone())).collect();
    Spec::new(&inputs, own).out(INT64).by(&[], widened)
}

/// Each integer type Loam computes in without a kernel of onnxruntime's, its
/// name, and pairs at its ends and between.
const TYPES: [(&str, i32, [[i64; 6]; 2]); 4] = [
    (
        "Uint8",
        UINT8,
        [[0, 255, 200, 3, 17, 128], [1, 255, 100, 7, 5, 2]],
    ),
    (
        "Uint16",
        UINT16,
        [
            [0, 65_535, 40_000, 3, 1_700, 32_768],
            [1, 65_535, 30_000, 7, 500, 2],
        ],
    ),
    (
        "Int16",
        INT16,
        [
            [0, -32_768, 30_000, -3, 1_700, 32_767],
            [1, 2, 30_000, 7, -500, 32_767],
        ],
    ),
    (
        "Uint32",
        UINT32,
        [
            [0, 4_294_967_295, 4_000_000_000, 3, 1_700, 2_147_483_648],
            [1, 4_294_967_295, 3_000_000_000, 7, 500, 2],
        ],
    ),
];

fn arithmetic(add: &mut impl FnMut(&str, Spec)) {
    for (name, ty, [a, b]) in TYPES {
        let pair = [("A", ty, int64(&[6], &a)), ("B", ty, int64(&[6], &b))];
        for op in ["Add", "Sub", "Mul", "Div", "Mod", "Max", "Min"] {
            add(&format!("{op}{name}"), held(op, &pair, &[], ty));
        }
        add(&format!("Less{name}"), held("Less", &pair, &[], INT64));
        for op in ["ReduceSum", "ReduceMax", "ReduceMin", "ReduceProd"] {
            let row = [("A", ty, int64(&[2, 3], &a))];
            add(
                &format!("{op}{name}"),
                held(op, &row, &[("keepdims", i(0))], ty),
            );
        }
        add(&format!("Sign{name}"), held("Sign", &pair[..1], &[], ty));
        let bounds = [
            pair[0].clone(),
            ("B", ty, int64(&[], &[4])),
            ("C", ty, int64(&[], &[120])),
        ];
        add(&format!("Clip{name}"), held("Clip", &bounds, &[], ty));
    }
    for (name, ty, [a, _]) in &TYPES[1..] {
        let fed = [
            ("A", *ty, int64(&[6], a)),
            ("B", *ty, int64(&[6], &[1, 4, 15, 0, 3, 7])),
        ];
        add(
            &format!("BitwiseXor{name}"),
            held("BitwiseXor", &fed, &[], *ty).opset(18),
        );
        if *ty != INT16 {
            for direction in ["LEFT", "RIGHT"] {
                let attrs = [("direction", s(direction))];
                let shift = held("BitShift", &fed, &attrs, *ty);
                // onnxruntime shifts no int64, and these are not negative.
                let scaled = if direction == "LEFT" { "Mul" } else { "Div" };
                add(
                    &format!("BitShift{}{name}", &direction[..1]),
                    shifted(shift, scaled),
                );
            }
        }
    }
}

/// `case`, a shift, by the powers of two of its amounts that `scaled` takes.
fn shifted(mut case: Spec, scaled: &str) -> Spec {
    let nodes = case
        .oracle
        .as_mut()
        .and_then(|o| o.nodes.as_mut())
        .expect("held states its nodes");
    let at = nodes
        .iter()
        .position(|n| n.op == "BitShift")
        .expect("the case shifts");
    nodes.splice(
        at..=at,
        [
            node("Pow", &["TWO", "WB"], &["P"], &[]),
            node(scaled, &["WA", "P"], &["R"], &[]),
        ],
    );
    let inits = &mut case.oracle.as_mut().expect("held states its nodes").inits;
    *inits = Some(named(&[("TWO", int64(&[], &[2]))]));
    case
}

/// To each type and from it.
fn casts(add: &mut impl FnMut(&str, Spec)) {
    let through = |fed: T, ty: i32, out: i32| {
        let nodes = vec![
            node("Cast", &["A"], &["H"], &[to(ty)]),
            node("Cast", &["H"], &["Y"], &[to(out)]),
        ];
        Spec::new(&[("A", fed)], nodes).out(out)
    };
    for (name, ty, [a, _]) in &TYPES[1..] {
        // Past the type either way, of which it keeps the low bits.
        let mut past = a.to_vec();
        past.extend([-1, -40_000, 70_000, 5_000_000_000]);
        let past = int64(&[10], &past);
        add(
            &format!("CastInt64To{name}"),
            through(past.clone(), *ty, INT64),
        );
        add(
            &format!("Cast{name}ToFloat"),
            through(int64(&[6], a), *ty, FLOAT),
        );
        let least = if *ty == INT16 { -2.75 } else { 2.75 };
        add(
            &format!("CastFloatTo{name}"),
            through(floats(&[4], &[0.0, least, 0.5, 32_767.0]), *ty, INT64),
        );
        // From one of the narrow types to another.
        let nodes = vec![
            node("Cast", &["A"], &["H"], &[to(*ty)]),
            node("Cast", &["H"], &["N"], &[to(INT8)]),
            node("Cast", &["N"], &["B"], &[to(*ty)]),
            node("Cast", &["B"], &["Y"], &[to(INT64)]),
        ];
        add(
            &format!("Cast{name}ThroughInt8"),
            Spec::new(&[("A", past)], nodes).out(INT64),
        );
    }
}

/// `op` over `fed`, each held as the type beside it first, and its result cast
/// to `out`. onnxruntime computes over the same types.
fn typed(op: &str, fed: &[(&str, i32, T)], attrs: &[(&str, Attr)], out: i32) -> Spec {
    let names: Vec<String> = fed.iter().map(|(name, ..)| format!("H{name}")).collect();
    let mut nodes: Vec<Node> = fed
        .iter()
        .zip(&names)
        .map(|((name, ty, _), held)| node("Cast", &[name], &[held], &[to(*ty)]))
        .collect();
    let operands: Vec<&str> = names.iter().map(String::as_str).collect();
    nodes.push(node(op, &operands, &["R"], attrs));
    nodes.push(node("Cast", &["R"], &["Y"], &[to(out)]));
    let inputs: Vec<(&str, T)> = fed.iter().map(|(name, _, t)| (*name, t.clone())).collect();
    Spec::new(&inputs, nodes).out(out)
}

/// `typed` over int32s, up to three.
fn over_int32(op: &str, fed: &[T], attrs: &[(&str, Attr)]) -> Spec {
    let fed: Vec<(&str, i32, T)> = ["A", "B", "C"]
        .into_iter()
        .zip(fed)
        .map(|(name, t)| (name, INT32, t.clone()))
        .collect();
    typed(op, &fed, attrs, INT64)
}

/// The operators Loam writes in others where they read an integer, since their
/// kernels take a float alone.
fn float_kernels(add: &mut impl FnMut(&str, Spec)) {
    let run = over_int32;
    let signed = int64(&[2, 3], &[0, -7, 3, 2_147_483_647, -2_147_483_647, 1]);
    for op in ["Abs", "Neg"] {
        add(
            &format!("{op}Int32"),
            run(op, std::slice::from_ref(&signed), &[]),
        );
    }
    add("ReluInt32", run("Relu", &[signed], &[]).opset(14));
    let bytes_of = int64(&[6], &[0, 255, 200, 3, 17, 128]);
    add(
        "AbsUint8",
        typed("Abs", &[("A", UINT8, bytes_of)], &[], INT64),
    );

    add(
        "PowInt32",
        run(
            "Pow",
            &[
                int64(&[7], &[2, -3, 0, 1, -1, -1, 7]),
                int64(&[7], &[30, 19, 0, 100, 101, 100, 11]),
            ],
            &[],
        ),
    );
    add(
        "PowInt32Negative",
        run(
            "Pow",
            &[int64(&[2, 1], &[-1, 2]), int64(&[4], &[-3, -2, -1, 3])],
            &[],
        ),
    );
    add(
        "PowByInt32",
        typed(
            "Pow",
            &[
                ("A", FLOAT, float(&[2, 3])),
                ("B", INT32, int64(&[3], &[2, -1, 3])),
            ],
            &[],
            FLOAT,
        ),
    );

    let means = int64(&[2, 3], &[-7, 3, 2, 5, 9, -1]);
    let along = |axis: i64, keep: i64| [("axes", ints(&[axis])), ("keepdims", i(keep))];
    add(
        "ReduceMeanInt32",
        run("ReduceMean", std::slice::from_ref(&means), &along(1, 0)),
    );
    add(
        "ReduceMeanInt32Kept",
        run("ReduceMean", &[means], &along(0, 1)),
    );
    add(
        "ReduceMeanInt32OfNoRows",
        run("ReduceMean", &[int64(&[0, 3], &[])], &along(1, 0)),
    );

    let window = [
        ("kernel_shape", ints(&[2, 2])),
        ("pads", ints(&[1, 0, 0, 1])),
    ];
    for (name, ty, least) in [("Uint8", UINT8, 0), ("Int8", INT8, -128)] {
        let values: Vec<i64> = (0..24).map(|k| least + (k * 87 + 13) % 256).collect();
        let fed = [("A", ty, int64(&[1, 2, 3, 4], &values))];
        add(
            &format!("MaxPool{name}"),
            typed("MaxPool", &fed, &window, INT64),
        );
    }
}

/// `MatMul` and `Gemm` of int32s, whose sums wrap.
fn matrices(add: &mut impl FnMut(&str, Spec)) {
    let run = over_int32;
    let counted = |dims: &[i64]| {
        let count: i64 = dims.iter().product();
        let values: Vec<i64> = (0..count).map(|k| k * 77_777 - 500_000).collect();
        int64(dims, &values)
    };
    for (name, a, b) in [
        ("", &[2_i64, 3, 4][..], &[4_i64, 2][..]),
        ("Batched", &[2, 1, 3, 4], &[3, 4, 2]),
        ("ByVector", &[2, 3, 4], &[4]),
        ("OfVector", &[4], &[2, 4, 3]),
        ("OfVectors", &[4], &[4]),
    ] {
        add(
            &format!("MatMulInt32{name}"),
            run("MatMul", &[counted(a), counted(b)], &[]),
        );
    }
    // onnxruntime computes no Gemm of an integer, so it computes the definition
    // in int64, and wraps it to the operands' 32 bits.
    let wrapped = |mut nodes: Vec<Node>, a: &str, b: &str| {
        nodes.push(node("Add", &[a, b], &["W"], &[]));
        nodes.push(node("Cast", &["W"], &["N"], &[to(INT32)]));
        nodes.push(node("Cast", &["N"], &["Y"], &[to(INT64)]));
        nodes
    };
    let sum = wrapped(vec![node("MatMul", &["A", "B"], &["AB"], &[])], "AB", "C");
    let gemm = [counted(&[2, 4]), counted(&[4, 3]), counted(&[2, 1])];
    add("GemmInt32", run("Gemm", &gemm, &[]).by(&[], sum));
    // A product less C, in uint32, whose -1 wraps. Without a C, beta scales
    // nothing.
    let small = int64(&[2, 2], &[1, 2, 3, 4]);
    let less = [
        ("A", UINT32, small.clone()),
        ("B", UINT32, small.clone()),
        ("C", UINT32, int64(&[2], &[8, 1])),
    ];
    let nodes = vec![
        node("MatMul", &["A", "B"], &["AB"], &[]),
        node("Sub", &["AB", "C"], &["W"], &[]),
        node("Cast", &["W"], &["N"], &[to(UINT32)]),
        node("Cast", &["N"], &["Y"], &[to(INT64)]),
    ];
    let case = typed("Gemm", &less, &[("beta", f(-1.0))], INT64);
    add("GemmUint32Less", case.by(&[], nodes));
    let product = vec![node("MatMul", &["A", "B"], &["Y"], &[])];
    let case = run("Gemm", &[small.clone(), small], &[("beta", f(0.5))]);
    add("GemmInt32WithoutC", case.by(&[], product));
    let scaled = [
        ("alpha", f(2.0)),
        ("beta", f(-3.0)),
        ("transA", i(1)),
        ("transB", i(1)),
    ];
    let gemm = [counted(&[4, 2]), counted(&[3, 4]), counted(&[3])];
    let factors = [("ALPHA", int64(&[], &[2])), ("BETA", int64(&[], &[-3]))];
    let sum = vec![
        node("Transpose", &["A"], &["AT"], &[]),
        node("Transpose", &["B"], &["BT"], &[]),
        node("MatMul", &["AT", "BT"], &["AB"], &[]),
        node("Mul", &["AB", "ALPHA"], &["P"], &[]),
        node("Mul", &["C", "BETA"], &["S"], &[]),
    ];
    let sum = wrapped(sum, "P", "S");
    add(
        "GemmInt32Scaled",
        run("Gemm", &gemm, &scaled).by(&factors, sum),
    );
}

/// `MatMulInteger16`, whose sums wrap in 32 bits.
fn products(add: &mut impl FnMut(&str, Spec)) {
    let spread = |ty: i32, dims: &[i64]| {
        let least = if ty == INT16 { -32_768 } else { 0 };
        let count: i64 = dims.iter().product();
        let values: Vec<i64> = (0..count)
            .map(|k| least + (k * 25_013 + 65_535) % 65_536)
            .collect();
        int64(dims, &values)
    };
    for (name, a, b, result) in [
        ("", INT16, INT16, INT32),
        ("Unsigned", UINT16, UINT16, UINT32),
        ("Mixed", UINT16, INT16, INT32),
    ] {
        let fed = [
            ("A", a, spread(a, &[2, 3, 4])),
            ("B", b, spread(b, &[4, 2])),
        ];
        add(
            &format!("MatMulInteger16{name}"),
            held("com.microsoft.MatMulInteger16", &fed, &[], result).microsoft(),
        );
    }
}

fn quantized(add: &mut impl FnMut(&str, Spec)) {
    let run = |op: &str, x: T, inits: &[(&str, T)], attrs: &[(&str, Attr)], out: i32| {
        over(op, &[("A", x)], inits, attrs, out).opset(21)
    };
    let far = || floats(&[2, 3], &[0.5, 1.5, -2.5, 1e6, -1e6, 1234.6]);
    let fine = |zero: T| [("S", scale(0.25)), ("Z", zero)];
    add(
        "QuantizeLinearU16",
        run(
            "QuantizeLinear",
            far(),
            &fine(byte(UINT16, 32_769)),
            &[],
            INT64,
        ),
    );
    add(
        "QuantizeLinearI16",
        run("QuantizeLinear", far(), &fine(byte(INT16, -7)), &[], INT64),
    );
    add(
        "QuantizeLinearToI16",
        run(
            "QuantizeLinear",
            float(&[2, 3]),
            &[("S", scale(0.001))],
            &[("output_dtype", i(i64::from(INT16)))],
            INT64,
        ),
    );
    let listed = |ty: i32, zeros: &[i64]| {
        [
            ("S", floats(&[3], &[0.5, 0.3, 2.0])),
            ("Z", integers(ty, &[3], zeros)),
        ]
    };
    for (name, ty, zeros) in [
        ("U16", UINT16, [7, 65_535, 32_768]),
        ("I16", INT16, [7, -32_768, 100]),
    ] {
        let wide = if ty == INT16 { 0 } else { 32_768 };
        let values: Vec<i64> = [-32_768, 32_767, 0, 5, -5, 1234]
            .map(|v: i64| v + wide)
            .to_vec();
        add(
            &format!("DequantizeLinear{name}"),
            run(
                "DequantizeLinear",
                integers(ty, &[3, 2], &values),
                &listed(ty, &zeros),
                &[("axis", i(0))],
                FLOAT,
            ),
        );
    }
    // Past a half's range, and past the integers it holds exactly.
    add(
        "DequantizeLinearU16F16",
        over(
            "DequantizeLinear",
            &[
                ("A", integers(UINT16, &[4], &[65_535, 65_520, 4_099, 7])),
                (
                    "S",
                    T {
                        ty: FLOAT16,
                        ..scale(0.001)
                    },
                ),
            ],
            &[],
            &[],
            FLOAT,
        )
        .opset(21),
    );
}

/// `ReduceSumInteger` of uint8, which is a uint32.
fn sums(add: &mut impl FnMut(&str, Spec)) {
    let attrs = [("axes", ints(&[1])), ("keepdims", i(0))];
    let case = over(
        "com.microsoft.ReduceSumInteger",
        &[("A", bytes(UINT8, &[2, 5]))],
        &[],
        &attrs,
        INT64,
    )
    .microsoft();
    let nodes = vec![node("ReduceSum", &["A", "AXES"], &["Y"], &attrs[1..])];
    add(
        "ReduceSumIntegerUint8",
        case.by(&[("AXES", int64(&[1], &[1]))], nodes),
    );
}
