//! The cases of the operators that read a tensor's bits: `BitCast`, and
//! onnxruntime's over weights packed in blocks. The onnxruntime these run on has
//! no kernel for the packed ones, so each case runs what the documentation says
//! over the weights `docs/PackedWeightFormats.md` makes of the bytes.

use half::{bf16, f16};
use loam_oracle::model::{
    Attr, BFLOAT16, BOOL, FLOAT, FLOAT16, INT8, INT32, INT64, Node, UINT8, UINT16, UINT32, node,
};

use super::block_format::{BF16, F16, F32, Format, GGUF, NVFP4, PTQ1_0, Q4_0, Q4_K, Q8_0};
use super::block_product::greatest;
use super::low_rank::rounded;
use super::{
    Elements, Named, Oracle, Spec, T, Values, count, f, float, floats, halves, held_in, i, int64,
    ints, named, one, only_operand, s, to,
};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    bit_casts(add);
    codes(add);
    dequantized(add);
    gathers(add);
    products(add);
    projections(add);
    mixtures(add);
}

/// The f32 bits of -0, 1.5, the least subnormal and -Inf.
const FLOAT_BITS: [u32; 4] = [0x8000_0000, 0x3FC0_0000, 1, 0xFF80_0000];

/// `FLOAT_BITS` as int32s.
fn whole_bits() -> Vec<i64> {
    FLOAT_BITS
        .iter()
        .map(|b| i64::from(b.cast_signed()))
        .collect()
}

fn bits_to_float(_: &Spec, _: &Named) -> Values {
    let data = FLOAT_BITS.iter().map(|b| f64::from(f32::from_bits(*b)));
    Values {
        dims: vec![4],
        data: Elements::Float(data.collect()),
    }
}

fn bits_of_float(_: &Spec, _: &Named) -> Values {
    Values {
        dims: vec![4],
        data: Elements::Int(whole_bits()),
    }
}

/// The f16 of each element, its bits read as a bf16's.
fn bits_of_half(_: &Spec, given: &Named) -> Values {
    let (halves, values) = only_operand(given);
    let data = values
        .floats()
        .iter()
        .map(|v| f64::from(bf16::from_bits(f16::from_f64(*v).to_bits())));
    Values {
        dims: halves.dims.clone(),
        data: Elements::Float(data.collect()),
    }
}

/// The bits of each float, as a uint32.
fn unsigned_bits_of_float(_: &Spec, given: &Named) -> Values {
    let (fed, values) = only_operand(given);
    let data = values
        .floats()
        .iter()
        .map(|v| i64::from((*v as f32).to_bits()));
    Values {
        dims: fed.dims.clone(),
        data: Elements::Int(data.collect()),
    }
}

/// The bits of each half, as a uint16.
fn unsigned_bits_of_half(_: &Spec, given: &Named) -> Values {
    let (halves, values) = only_operand(given);
    let data = values
        .floats()
        .iter()
        .map(|v| i64::from(f16::from_f64(*v).to_bits()));
    Values {
        dims: halves.dims.clone(),
        data: Elements::Int(data.collect()),
    }
}

/// The low byte of each element, read as an int8.
fn bits_of_byte(_: &Spec, given: &Named) -> Values {
    let (bytes, values) = only_operand(given);
    let data = values
        .ints()
        .iter()
        .map(|v| i64::from(u8::try_from(*v).unwrap().cast_signed()));
    Values {
        dims: bytes.dims.clone(),
        data: Elements::Int(data.collect()),
    }
}

/// Each element, which is 0 or 1.
fn bits_of_bool(_: &Spec, given: &Named) -> Values {
    let (bools, values) = only_operand(given);
    Values {
        dims: bools.dims.clone(),
        data: Elements::Int(values.ints().to_vec()),
    }
}

fn bit_casts(add: &mut impl FnMut(&str, Spec)) {
    let between = |a: T, held: i32, read: i32, out: i32| {
        let nodes = vec![
            node("Cast", &["A"], &["H"], &[to(held)]),
            node("BitCast", &["H"], &["R"], &[to(read)]),
            node("Cast", &["R"], &["Y"], &[to(out)]),
        ];
        Spec::new(&[("A", a)], nodes).opset(26).out(out)
    };
    add(
        "BitCastToFloat",
        between(int64(&[4], &whole_bits()), INT32, FLOAT, FLOAT).exact(bits_to_float),
    );
    let given = floats(&[4], &FLOAT_BITS.map(|b| f64::from(f32::from_bits(b))));
    add(
        "BitCastUint32ToFloat",
        between(int64(&[4], &whole_bits()), UINT32, FLOAT, FLOAT).exact(bits_to_float),
    );
    add(
        "BitCastFloatToUint32",
        between(given.clone(), FLOAT, UINT32, INT64).exact(unsigned_bits_of_float),
    );
    add(
        "BitCastHalfToUint16",
        between(float(&[6]), FLOAT16, UINT16, INT64).exact(unsigned_bits_of_half),
    );
    add(
        "BitCastOfFloat",
        between(given, FLOAT, INT32, INT64).exact(bits_of_float),
    );
    add(
        "BitCastHalf",
        between(
            floats(&[4], &[1.0, -2.5, 0.0, 65504.0]),
            FLOAT16,
            BFLOAT16,
            FLOAT,
        )
        .exact(bits_of_half),
    );
    add(
        "BitCastByte",
        between(int64(&[4], &[0, 127, 128, 255]), UINT8, INT8, INT64).exact(bits_of_byte),
    );
    add(
        "BitCastBool",
        between(int64(&[2], &[0, 1]), BOOL, UINT8, INT64).exact(bits_of_bool),
    );
}

/// `op` of the `given`, each held as `ty`, which its documentation, or a hand,
/// computes as `made`. `count` is the second operand of `Unpack`.
fn coded_as(
    ty: i32,
    op: &str,
    (given, made): (T, T),
    count: Option<i64>,
    attrs: &[(&str, Attr)],
) -> Spec {
    let mut operands = vec!["H"];
    let mut inits = Vec::new();
    if let Some(n) = count {
        operands.push("N");
        inits.push(("N", int64(&[], &[n])));
    }
    let nodes = vec![
        node("Cast", &["A"], &["H"], &[to(ty)]),
        node(op, &operands, &["R"], attrs),
        node("Cast", &["R"], &["Y"], &[to(INT64)]),
    ];
    let case = Spec::new(&[("A", given)], nodes).inits(&inits).out(INT64);
    already(case, made, vec![node("Identity", &["MADE"], &["Y"], &[])])
}

/// The case `c` of opset 29, which onnxruntime runs by `nodes` over `MADE`, what
/// the documentation makes of its bytes.
fn already(c: Spec, made: T, nodes: Vec<Node>) -> Spec {
    Spec {
        oracle: Some(Oracle {
            inits: Some(named(&[("MADE", made)])),
            nodes: Some(nodes),
            opset: Some(24),
            ..Oracle::default()
        }),
        ..c.opset(29)
    }
}

fn codes(add: &mut impl FnMut(&str, Spec)) {
    let bits = |n: i64| vec![("bits", i(n))];
    let coded = |op: &str, pair: (T, T), count, attrs: &[(&str, Attr)]| {
        coded_as(UINT8, op, pair, count, attrs)
    };
    let grouped = |radix: i64, size: i64| vec![("radix", i(radix)), ("group_size", i(size))];
    let first = [("axis", i(0)), ("bits", i(5))];
    // The codes and their words: "with default UINT8 storage", over an axis
    // between others, "partial group [1, 2] becomes [7]", and two groups of 5
    // bits, 7 and 26, the second across a byte's end.
    let whole = || {
        (
            int64(&[8], &[0, 1, 2, 3, 4, 5, 6, 7]),
            int64(&[3], &[136, 198, 250]),
        )
    };
    let rows = || {
        (
            int64(&[3, 2], &[1, 31, 2, 0, 3, 16]),
            int64(&[2, 2], &[65, 31, 12, 64]),
        )
    };
    let ternary = || (int64(&[7], &[0, 1, 2, 0, 1, 1, 2]), int64(&[2], &[102, 7]));
    let across = || (int64(&[6], &[1, 2, 0, 2, 2, 2]), int64(&[2], &[71, 3]));
    let back = |(codes, words): (T, T)| (words, codes);

    add("Pack", coded("Pack", whole(), None, &bits(3)));
    add("PackFirst", coded("Pack", rows(), None, &first));
    add(
        "PackTernary",
        coded("Pack", ternary(), None, &grouped(3, 5)),
    );
    add("PackAcross", coded("Pack", across(), None, &grouped(3, 3)));
    add("Unpack", coded("Unpack", back(whole()), Some(8), &bits(3)));
    add(
        "UnpackFirst",
        coded("Unpack", back(rows()), Some(3), &first),
    );
    add(
        "UnpackTernary",
        coded("Unpack", back(ternary()), Some(7), &grouped(3, 5)),
    );
    add(
        "UnpackAcross",
        coded("Unpack", back(across()), Some(6), &grouped(3, 3)),
    );
    // "Unused high bits in the final input word of each row are padding".
    let padded = (int64(&[1], &[255]), int64(&[2], &[7, 7]));
    add("UnpackPadded", coded("Unpack", padded, Some(2), &bits(3)));
    // "With UINT32 storage", the seventh code across the words, whose first is
    // past an int32.
    let words = || {
        (
            int64(&[8], &[1, 2, 3, 4, 5, 6, 7, 8]),
            int64(&[2], &[3_427_929_153, 65]),
        )
    };
    let stored = ("output_type", i(i64::from(UINT32)));
    add(
        "PackUint32",
        coded("Pack", words(), None, &[stored.clone(), ("bits", i(5))]),
    );
    let short = (int64(&[3], &[1, 2, 3]), int64(&[1], &[3137]));
    add(
        "PackUint32Short",
        coded("Pack", short, None, &[stored, ("bits", i(5))]),
    );
    add(
        "UnpackUint32",
        coded_as(UINT32, "Unpack", back(words()), Some(8), &bits(5)),
    );
    // As many codes as the run is told, 7 of the 8.
    for (name, op, given, made) in [
        (
            "PackCounted",
            "Pack",
            vec![0, 1, 2, 0, 1, 1, 2, 2],
            ternary().1,
        ),
        ("UnpackCounted", "Unpack", vec![102, 7], ternary().0),
    ] {
        let mut nodes = vec![node("Cast", &["A"], &["H"], &[to(UINT8)])];
        if op == "Pack" {
            nodes.push(node("Range", &["ZERO", "E", "ONE"], &["PLACES"], &[]));
            nodes.push(node("Gather", &["H", "PLACES"], &["TAKEN"], &[]));
        }
        let operands = [&["TAKEN"][..], &["H", "E"]][usize::from(op == "Unpack")];
        nodes.push(node(op, operands, &["R"], &grouped(3, 5)));
        nodes.push(node("Cast", &["R"], &["Y"], &[to(INT64)]));
        let codes = int64(&[given.len() as i64], &given);
        let case = Spec::new(&[("A", codes), ("E", int64(&[], &[7]))], nodes)
            .inits(&[("ZERO", int64(&[], &[0])), ("ONE", int64(&[], &[1]))])
            .out(INT64)
            .counted();
        add(
            name,
            already(case, made, vec![node("Identity", &["MADE"], &["Y"], &[])]),
        );
    }
}

fn dequantized(add: &mut impl FnMut(&str, Spec)) {
    let decoded = |format: Format, element: Option<i32>| {
        let (packed, table) = format.packed(&[2], format.elements);
        let bytes = T {
            ty: INT64,
            dims: vec![packed.dims.iter().product()],
            ..packed
        };
        let mut attrs = vec![
            ("format", s(&format!("gguf:{}", format.name))),
            ("shape", ints(&[2, format.elements])),
        ];
        attrs.extend(element.map(|e| ("output_dtype", i(i64::from(e)))));
        let nodes = vec![
            node("Cast", &["A"], &["H"], &[to(UINT8)]),
            node("DequantizePacked", &["H"], &["R"], &attrs),
            node("Cast", &["R"], &["Y"], &[to(FLOAT)]),
        ];
        let case = Spec::new(&[("A", bytes)], nodes);
        already(
            case,
            table,
            rounded("MADE", element.unwrap_or(FLOAT), "Y").into(),
        )
    };
    for format in GGUF {
        let name = format.name.to_uppercase().replace('_', "");
        add(&format!("Dequantize{name}"), decoded(format, None));
    }
    add("DequantizeToHalf", decoded(Q4_K, Some(FLOAT16)));
}

fn gathers(add: &mut impl FnMut(&str, Spec)) {
    let ids = int64(&[2, 3], &[1, 4, -1, 0, 5, 1 << 40]);
    // "Negative indices and indices >= vocab_size select row 0."
    let read = int64(&[2, 3], &[1, 4, 0, 0, 0, 0]);
    let mut gathered = |name: &str, format: Format, width: i64, element: Option<i32>| {
        let mut attrs = vec![("packed_type", i(format.number)), ("K", i(width))];
        attrs.extend(element.map(|e| ("output_dtype", i(i64::from(e)))));
        let (packed, table) = format.packed(&[5], width);
        let own = [
            node("com.microsoft.GatherPacked", &["W", "A"], &["R"], &attrs),
            node("Cast", &["R"], &["Y"], &[to(FLOAT)]),
        ];
        let by = vec![
            node("Gather", &["TABLE", "READ"], &["G"], &[]),
            node("Cast", &["G"], &["R"], &[to(element.unwrap_or(BFLOAT16))]),
            node("Cast", &["R"], &["Y"], &[to(FLOAT)]),
        ];
        let case = Spec::new(&[("A", ids.clone())], own.to_vec())
            .inits(&[("W", packed)])
            .microsoft()
            .by(&[("TABLE", table), ("READ", read.clone())], by);
        add(&format!("GatherPacked{name}"), case);
    };
    gathered("Float", F32, 4, Some(FLOAT));
    gathered("Half", F16, 6, Some(FLOAT));
    gathered("DefaultDtype", F32, 4, None);
    gathered("Bf16", BF16, 4, Some(FLOAT16));
    gathered("Q8", Q8_0, 64, Some(FLOAT));
    gathered("Q4", Q4_0, 32, Some(FLOAT));
    gathered("Ptq1", PTQ1_0, 128, Some(FLOAT));
}

/// Activations of the shape `dims`, few of whose bits are set, so that a sum of
/// products is exact in f32.
fn activations(dims: &[i64]) -> T {
    let values: Vec<f64> = halves(count(dims)).iter().map(|v| v / 4.0).collect();
    floats(dims, &values)
}

/// `MatMulPacked` of `A` in `element` by 3 rows of `width` elements in `format`.
/// The nodes `after` compute `M`, before it is rounded, of `P`, the product, and
/// of `Q`, the product rounded to `element`.
fn product(
    a: &[i64],
    element: i32,
    (format, width): (Format, i64),
    attrs: &[(&str, Attr)],
    after: &[Node],
) -> Spec {
    let (packed, table) = format.packed(&[3], width);
    let mut own = vec![
        ("packed_type", i(format.number)),
        ("K", i(width)),
        ("N", i(3)),
    ];
    own.extend_from_slice(attrs);
    let is_scaled = format.number == NVFP4.number;
    let operands: &[&str] = if is_scaled {
        &["A", "W", "G"]
    } else {
        &["A", "W"]
    };
    let mut held = vec![("W", packed)];
    if is_scaled {
        held.push(("G", floats(&[], &[0.75])));
    }
    let case = Spec::new(
        &[("A", activations(a))],
        one("com.microsoft.MatMulPacked", operands, &own),
    )
    .inits(&held)
    .microsoft();
    let mut nodes = Vec::from(rounded("TABLE", element, "RW"));
    nodes.extend([
        node("Transpose", &["RW"], &["TW"], &[("perm", ints(&[1, 0]))]),
        node("MatMul", &["WA", "TW"], &["P"], &[]),
    ]);
    nodes.extend(rounded("P", element, "Q"));
    nodes.extend_from_slice(after);
    let read = attrs.iter().any(|(n, _)| *n == "output_dtype");
    nodes.extend(rounded("M", if read { FLOAT } else { element }, "Y"));
    let mut also = vec![("TABLE", table)];
    also.extend(held.iter().skip(1).cloned());
    also.extend([("CAP", floats(&[], &[2.5]))]);
    held_in(case, |_| element, &also, &nodes)
}

fn products(add: &mut impl FnMut(&str, Spec)) {
    let as_is = [node("Identity", &["P"], &["M"], &[])];
    add(
        "MatMulPacked",
        product(&[2, 2, 64], BFLOAT16, (Q8_0, 64), &[], &as_is),
    );
    add(
        "MatMulPackedVector",
        product(&[8], FLOAT16, (F32, 8), &[], &as_is),
    );
    let scaled = [node("Mul", &["P", "G"], &["M"], &[])];
    add(
        "MatMulPackedNvfp4",
        product(&[2, 128], BFLOAT16, (NVFP4, 128), &[], &scaled),
    );

    // An epilogue, over the product once it is rounded.
    let widened = ("output_dtype", i(i64::from(FLOAT)));
    let ended = |kind: &str| [("activation_type", s(kind)), widened.clone()];
    let squared = [
        node("Relu", &["Q"], &["L"], &[]),
        node("Mul", &["L", "L"], &["M"], &[]),
    ];
    add(
        "MatMulPackedRelu2",
        product(&[4, 8], FLOAT16, (BF16, 8), &ended("relu2"), &squared),
    );
    let silu = [
        node("Sigmoid", &["Q"], &["L"], &[]),
        node("Mul", &["Q", "L"], &["M"], &[]),
    ];
    add(
        "MatMulPackedSilu",
        product(&[4, 8], BFLOAT16, (BF16, 8), &ended("swish"), &silu),
    );
    let capped = [
        node("Div", &["Q", "CAP"], &["D"], &[]),
        node("Tanh", &["D"], &["L"], &[]),
        node("Mul", &["L", "CAP"], &["M"], &[]),
    ];
    let mut attrs = ended("softcap").to_vec();
    attrs.push(("softcap", f(2.5)));
    add(
        "MatMulPackedSoftcap",
        product(&[2, 128], FLOAT16, (PTQ1_0, 128), &attrs, &capped),
    );
}

/// `PackedAttentionProjection` over 3 tokens of 32 elements, each weight in a
/// format of its own, whose `Y` is its output `output`: what `read`, pairs of an
/// input and a weight, multiply to, side by side.
fn projected(output: usize, read: &[(&str, &str)]) -> Spec {
    let weights = [
        ("WQ", 4, F32),
        ("WK", 2, Q8_0),
        ("WV", 2, BF16),
        ("WR", 3, F16),
        ("WG", 1, Q8_0),
        ("WS", 5, BF16),
    ]
    .map(|(name, rows, format)| (name, format, format.packed(&[rows], 32)));
    let kinds = ["wq", "wk", "wv", "wr", "wgate", "wsink"].map(|n| format!("{n}_packed_type"));
    let mut attrs = vec![
        ("K", i(32)),
        ("N_q", i(4)),
        ("N_kv", i(2)),
        ("N_r", i(3)),
        ("N_gate", i(1)),
        ("N_sink", i(5)),
    ];
    for (kind, (_, format, _)) in kinds.iter().zip(&weights) {
        attrs.push((kind, i(format.number)));
    }
    let held: Vec<(&str, T)> = weights
        .iter()
        .map(|(n, _, (packed, _))| (*n, packed.clone()))
        .collect();
    let tables: Vec<(&str, T)> = weights
        .iter()
        .map(|(n, _, (_, table))| (*n, table.clone()))
        .collect();
    let operands = ["A", "B", "C", "WQ", "WK", "WV", "WR", "WG", "WS"];
    // Each input's own elements, so that none stands for another.
    let elements: Vec<f64> = halves(9 * 32).iter().map(|v| v / 4.0).collect();
    let [a, b, c] = [0, 1, 2].map(|at| floats(&[3, 32], &elements[96 * at..][..96]));
    let mut outputs = ["O0", "O1", "O2", "O3", "O4"];
    outputs[output] = "Y";
    let case = Spec::new(
        &[("A", a), ("B", b), ("C", c)],
        vec![node(
            "com.microsoft.PackedAttentionProjection",
            &operands,
            &outputs,
            &attrs,
        )],
    )
    .inits(&held)
    .microsoft();
    let mut nodes = Vec::new();
    let mut parts = Vec::new();
    for (input, weight) in read {
        let [r, t, p] = ["R", "T", "P"].map(|n| format!("{n}{weight}"));
        nodes.extend(rounded(weight, BFLOAT16, &r));
        nodes.extend([
            node("Transpose", &[&r], &[&t], &[("perm", ints(&[1, 0]))]),
            node("MatMul", &[input, &t], &[&p], &[]),
        ]);
        parts.push(p);
    }
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    nodes.push(node("Concat", &parts, &["M"], &[("axis", i(1))]));
    nodes.extend(rounded("M", BFLOAT16, "Y"));
    held_in(case, |_| BFLOAT16, &tables, &nodes)
}

fn projections(add: &mut impl FnMut(&str, Spec)) {
    let both = [("WB", "WK"), ("WC", "WV")];
    add("PackedProjectionQuery", projected(0, &[("WA", "WQ")]));
    add("PackedProjectionKeyValue", projected(1, &both));
    add("PackedProjectionRelative", projected(2, &[("WA", "WR")]));
    add("PackedProjectionGate", projected(3, &[("WA", "WG")]));
    add("PackedProjectionSink", projected(4, &[("WA", "WS")]));
}

/// How a case of `MoEPacked` routes: the nodes that write `V`, what an expert is
/// weighed by, of the scores `WR`, whether the weights are normalized, and what
/// is added to their sum and multiplies them.
struct Routes {
    attrs: Vec<(&'static str, Attr)>,
    values: Node,
    is_given: bool,
}

/// `MoEPacked` over 4 tokens of 64 elements in `element`, each picking 2 of 3
/// experts of 32, whose weights are in the formats `gate`, `up` and `down`.
fn mixed(
    dims: &[i64],
    element: i32,
    [gate, down]: [Format; 2],
    up: Option<Format>,
    routes: Routes,
) -> Spec {
    let (gate_bytes, gate_table) = gate.packed(&[3, 32], 64);
    let (down_bytes, down_table) = down.packed(&[3, 64], 32);
    let mut held = vec![("W1", gate_bytes), ("W2", down_bytes)];
    let mut tables = vec![("W1", gate_table), ("W2", down_table)];
    let kind = if up.is_some() { "swiglu" } else { "relu2" };
    let mut attrs = vec![
        ("activation_type", s(kind)),
        ("gate_type", i(gate.number)),
        ("down_type", i(down.number)),
        ("k", i(2)),
    ];
    attrs.extend(routes.attrs);
    if let Some(format) = up {
        let (bytes, table) = format.packed(&[3, 32], 64);
        held.push(("W3", bytes));
        tables.push(("W3", table));
        attrs.push(("up_type", i(format.number)));
    }
    let third = if up.is_some() { "W3" } else { "" };
    let given = if routes.is_given { "V" } else { "" };
    let scales = [
        ("S1", floats(&[3], &[0.5, 0.25, 1.5])),
        ("S2", floats(&[3], &[0.125, 1.0, 0.5])),
    ];
    held.extend(scales.clone());
    tables.extend(scales);
    let shares = floats(
        &[4, 3],
        &[
            0.5, 0.25, 1.0, 0.0, 0.0, 2.0, 0.75, 0.125, 0.0, 1.0, 2.0, 3.0,
        ],
    );
    if routes.is_given {
        held.push(("V", shares.clone()));
    }
    let logits = [
        0.5, 1.5, -0.5, 2.0, 0.25, -1.0, -0.75, 0.0, 1.0, 1.25, -2.0, 0.75,
    ];
    let operands = ["A", "R", "W1", third, "W2", given, "S1", "S2"];
    let case = Spec::new(
        &[("A", activations(dims)), ("R", floats(&[4, 3], &logits))],
        one("com.microsoft.MoEPacked", &operands, &attrs),
    )
    .inits(&held)
    .microsoft();

    tables.extend([
        ("SHARES", shares),
        ("ROWS", int64(&[2], &[4, 64])),
        ("SHAPE", int64(&[i64::try_from(dims.len()).unwrap()], dims)),
        ("PICKED", int64(&[1], &[2])),
        ("LAST", int64(&[1], &[-1])),
        ("ACROSS", int64(&[2], &[1, 2])),
        ("ZERO", int64(&[1], &[0])),
        ("EPSILON", floats(&[], &[0.5])),
        ("FACTOR", floats(&[], &[2.0])),
        ("NONE", floats(&[], &[0.0])),
        ("ONE", floats(&[], &[1.0])),
    ]);
    let mut nodes = vec![node("Reshape", &["WA", "ROWS"], &["X"], &[])];
    nodes.extend(expert_product("X", "W1", "S1", "P1", element));
    if up.is_some() {
        nodes.extend(expert_product("X", "W3", "S1", "P3", element));
        nodes.extend([
            node("Sigmoid", &["P1"], &["SG"], &[]),
            node("Mul", &["P1", "SG"], &["AC"], &[]),
            node("Mul", &["AC", "P3"], &["I"], &[]),
        ]);
    } else {
        nodes.extend([
            node("Relu", &["P1"], &["AC"], &[]),
            node("Mul", &["AC", "AC"], &["I"], &[]),
        ]);
    }
    nodes.extend(expert_product("I", "W2", "S2", "P2", element));
    nodes.push(routes.values);
    nodes.extend(greatest("WR", "PICKED", "PICKS"));
    nodes.extend([
        node("Cast", &["PICKS"], &["PB"], &[to(BOOL)]),
        node("Where", &["PB", "V", "NONE"], &["KEPT"], &[]),
    ]);
    nodes.extend(weighed(&attrs, routes.is_given));
    nodes.extend([
        node("Transpose", &["SHARE"], &["ST"], &[("perm", ints(&[1, 0]))]),
        node("Unsqueeze", &["ST", "LAST"], &["SU"], &[]),
        node("Mul", &["P2", "SU"], &["GP"], &[]),
        node("ReduceSum", &["GP", "ZERO"], &["RM"], &[("keepdims", i(0))]),
        node("Reshape", &["RM", "SHAPE"], &["M"], &[]),
    ]);
    nodes.extend(rounded("M", element, "Y"));
    held_in(
        case,
        |name| if name == "A" { element } else { FLOAT },
        &tables,
        &nodes,
    )
}

/// The nodes that write `y`, the rows `x` through each expert's own `weight`,
/// times its own scale.
fn expert_product(x: &str, weight: &str, scale: &str, y: &str, element: i32) -> Vec<Node> {
    let [r, t, p, u] = ["R", "T", "P", "U"].map(|n| format!("{y}_{n}"));
    let mut nodes = Vec::from(rounded(weight, element, &r));
    nodes.extend([
        node("Transpose", &[&r], &[&t], &[("perm", ints(&[0, 2, 1]))]),
        node("MatMul", &[x, &t], &[&p], &[]),
        node("Unsqueeze", &[scale, "ACROSS"], &[&u], &[]),
        node("Mul", &[&p, &u], &[y], &[]),
    ]);
    nodes
}

/// The nodes that write `SHARE` of `KEPT`, the weights of the picked experts,
/// normalized where `attrs` ask for it, with `EPSILON` and by `FACTOR` where the
/// weights are given.
fn weighed(attrs: &[(&str, Attr)], is_given: bool) -> Vec<Node> {
    let is_normalized = attrs.iter().any(|(n, _)| *n == "normalize_routing_weights");
    let mut nodes = if is_normalized {
        vec![
            node("ReduceSum", &["KEPT", "LAST"], &["SUM"], &[]),
            node(
                "Add",
                &["SUM", if is_given { "EPSILON" } else { "NONE" }],
                &["OVER"],
                &[],
            ),
            node("Div", &["KEPT", "OVER"], &["EVEN"], &[]),
        ]
    } else {
        vec![node("Identity", &["KEPT"], &["EVEN"], &[])]
    };
    let factor = if is_given { "FACTOR" } else { "ONE" };
    nodes.push(node("Mul", &["EVEN", factor], &["SHARE"], &[]));
    nodes
}

fn mixtures(add: &mut impl FnMut(&str, Spec)) {
    let normalized = ("normalize_routing_weights", i(1));
    add(
        "MoEPacked",
        mixed(
            &[2, 2, 64],
            BFLOAT16,
            [Q8_0, F16],
            Some(BF16),
            Routes {
                attrs: vec![("routing_type", s("softmax")), normalized.clone()],
                values: node("Softmax", &["WR"], &["V"], &[("axis", i(-1))]),
                is_given: false,
            },
        ),
    );
    add(
        "MoEPackedSigmoid",
        mixed(
            &[4, 64],
            BFLOAT16,
            [NVFP4, Q8_0],
            None,
            Routes {
                attrs: vec![("routing_type", s("sigmoid"))],
                values: node("Sigmoid", &["WR"], &["V"], &[]),
                is_given: false,
            },
        ),
    );
    add(
        "MoEPackedGiven",
        mixed(
            &[4, 64],
            BFLOAT16,
            [BF16, BF16],
            Some(NVFP4),
            Routes {
                attrs: vec![
                    ("routing_type", s("softmax")),
                    normalized,
                    ("routing_epsilon", f(0.5)),
                    ("routed_scaling_factor", f(2.0)),
                ],
                values: node("Identity", &["SHARES"], &["V"], &[]),
                is_given: true,
            },
        ),
    );
}
