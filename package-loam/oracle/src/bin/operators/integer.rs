//! The cases of the operators over 16-bit and unsigned integers. onnxruntime
//! computes few of them in those types, so most cases run over int64s, whose
//! result is cast to the type and so wraps to it.

use loam_oracle::model::{
    Attr, FLOAT, INT8, INT16, INT32, INT64, Node, UINT8, UINT16, UINT32, node,
};

use super::quantization::{byte, bytes, over, scale};
use super::{Spec, T, float, floats, i, int64, integers, ints, named, s, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    arithmetic(add);
    casts(add);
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
