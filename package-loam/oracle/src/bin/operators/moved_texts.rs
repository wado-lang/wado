//! The cases of the operators that move, compare or cast strings, and of the
//! strings a model holds, over the texts `texts.rs` spells and numbers.

use loam_oracle::model::{
    Attr, BOOL, FLOAT, FLOAT16, INT32, INT64, Node, STRING, UINT32, node, text_tensor,
};

use super::texts::{Attrs, beside_texts, number, over, strs};
use super::{Spec, T, floats, i, int32, int64, s, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    moves(add);
    reshapes(add);
    picks(add);
    compared(add);
    held(add);
    casts_to_texts(add);
    casts_of_texts(add);
}

/// A `Cast` of `x` to `ty`.
fn cast(x: &str, ty: i32, y: &str) -> Node {
    node("Cast", &[x], &[y], &[to(ty)])
}

const WORDS: [&str; 6] = ["cat", "dog", "", "鳥", "cat", "ox"];

/// The texts of `WORDS` and `MORE`, in the order the cases number them.
const SEEN: [&str; 8] = ["cat", "dog", "", "鳥", "ox", "one", "two", "three"];

const MORE: [&str; 3] = ["one", "two", "three"];

/// `op` over `WORDS`, `[2, 3]`, as its first operand, and `inits` after it.
fn moved(op: &str, inits: &[(&str, T)], attrs: Attrs) -> Spec {
    let mut inputs = vec!["S0"];
    inputs.extend(inits.iter().map(|(name, _)| *name));
    let nodes = vec![node(op, &inputs, &["T"], attrs), number("T", &SEEN, "Y")];
    over(&[(&[2, 3], &WORDS)], nodes).inits(inits)
}

/// Where each of `texts` stands in `SEEN`.
fn seen_at(dims: &[i64], texts: &[&str]) -> T {
    let place = |text: &&str| SEEN.iter().position(|seen| seen == text).unwrap();
    let places: Vec<i64> = texts
        .iter()
        .map(|text| i64::try_from(place(text)).unwrap())
        .collect();
    int64(dims, &places)
}

/// `spec`, of `op` over `WORDS`, `[2, 3]`, and `inits`, which fills with `fill`.
/// onnxruntime has no kernel of it over strings, so it moves the places the
/// texts take in `SEEN`, counted from that of `fill`.
fn by_places(spec: Spec, op: &str, inits: &[(&str, T)], fill: &str, attrs: Attrs) -> Spec {
    let mut inputs = vec!["From0"];
    inputs.extend(inits.iter().map(|(name, _)| *name));
    let mut held = inits.to_vec();
    held.push(("Places", seen_at(&[2, 3], &WORDS)));
    held.push(("Fill", seen_at(&[], &[fill])));
    spec.by(
        &held,
        vec![
            node("Sub", &["Places", "Fill"], &["From0"], &[]),
            node(op, &inputs, &["P"], attrs),
            node("Add", &["P", "Fill"], &["Y"], &[]),
        ],
    )
}

/// The operators that move the elements of one operand.
fn moves(add: &mut impl FnMut(&str, Spec)) {
    let list = |values: &[i64]| int64(&[i64::try_from(values.len()).unwrap()], values);
    add(
        "TextReshape",
        moved("Reshape", &[("L", list(&[3, -1]))], &[]),
    );
    add("TextFlatten", moved("Flatten", &[], &[("axis", i(0))]));
    add(
        "TextUnsqueeze",
        moved("Unsqueeze", &[("L", list(&[0, 3]))], &[]),
    );
    add("TextTranspose", moved("Transpose", &[], &[]));
    add(
        "TextExpand",
        moved("Expand", &[("L", list(&[2, 2, 3]))], &[]),
    );
    add("TextTile", moved("Tile", &[("L", list(&[1, 2]))], &[]));
    add(
        "TextSlice",
        moved(
            "Slice",
            &[
                ("From", list(&[2])),
                ("To", list(&[-4])),
                ("Along", list(&[1])),
                ("By", list(&[-2])),
            ],
            &[],
        ),
    );
    add(
        "TextGather",
        moved("Gather", &[("L", list(&[2, -3]))], &[("axis", i(1))]),
    );
    let places = int64(&[1, 3], &[1, 0, 1]);
    add(
        "TextGatherElements",
        moved("GatherElements", &[("L", places)], &[]),
    );
    let places = int64(&[2, 2], &[1, 2, 0, 0]);
    add("TextGatherND", moved("GatherND", &[("L", places)], &[]));
    for (name, amounts, attrs) in [
        ("TextPad", [0, 1, 1, 0], vec![]),
        ("TextPadReflect", [0, 2, 0, 1], vec![("mode", s("reflect"))]),
    ] {
        let by = [("L", list(&amounts))];
        let pad = moved("Pad", &by, &attrs);
        add(name, by_places(pad, "Pad", &by, "", &attrs));
    }
    add(
        "TextReverseSequence",
        moved(
            "ReverseSequence",
            &[("L", list(&[3, 2]))],
            &[("batch_axis", i(0)), ("time_axis", i(1))],
        ),
    );
    add(
        "TextArrayFeatureExtractor",
        moved(
            "ai.onnx.ml.ArrayFeatureExtractor",
            &[("L", list(&[2, 0]))],
            &[],
        ),
    );
    let split = vec![
        node("Split", &["S0", "L"], &["P", "Q"], &[("axis", i(1))]),
        node("StringConcat", &["P", "Q"], &["T"], &[]),
        number("T", &["catdog", "cat", "鳥cat", "鳥ox"], "Y"),
    ];
    add(
        "TextSplit",
        over(&[(&[2, 3], &WORDS)], split).inits(&[("L", list(&[1, 2]))]),
    );
}

/// The rarer operators that move the elements of one operand, and `Size`.
fn reshapes(add: &mut impl FnMut(&str, Spec)) {
    let fed = |dims: &[i64], op: &str, attrs: Attrs| {
        let count = usize::try_from(dims.iter().product::<i64>()).unwrap();
        let nodes = vec![node(op, &["S0"], &["T"], attrs), number("T", &SEEN, "Y")];
        over(&[(dims, &WORDS[..count])], nodes)
    };
    add("TextSqueeze", fed(&[1, 2, 3], "Squeeze", &[]));
    let blocks = [("blocksize", i(2))];
    // Of one channel, a block takes the order of its depth. onnxruntime moves no
    // strings between the two.
    let [deep, wide] = [[1, 4, 1, 1], [1, 1, 2, 2]];
    for (name, op, from, into) in [
        ("TextDepthToSpace", "DepthToSpace", deep, wide),
        ("TextSpaceToDepth", "SpaceToDepth", wide, deep),
    ] {
        let laid = [("Laid", seen_at(&into, &WORDS[..4]))];
        let same = vec![node("Identity", &["Laid"], &["Y"], &[])];
        add(name, fed(&from, op, &blocks).by(&laid, same));
    }
    let (unfold, sized) = (
        "com.microsoft.UnfoldTensor",
        [("size", i(2)), ("dim", i(1))],
    );
    let unfolded = moved(unfold, &[], &sized);
    add(
        "TextUnfoldTensor",
        by_places(unfolded, unfold, &[], "", &sized),
    );
    add(
        "TextExpandDims",
        moved("com.microsoft.ExpandDims", &[("L", int32(&[], &[1]))], &[]),
    );
    add(
        "TextContribGatherND",
        moved(
            "com.microsoft.GatherND",
            &[("L", int64(&[2, 2], &[1, 2, 0, 0]))],
            &[],
        ),
    );
    for (name, op, inits, opset) in [
        ("TextTrilu", "Trilu", vec![], 14),
        (
            "TextCenterCropPad",
            "CenterCropPad",
            vec![("L", int64(&[2], &[3, 2]))],
            18,
        ),
    ] {
        let filled = moved(op, &inits, &[]).opset(opset);
        add(name, by_places(filled, op, &inits, "", &[]));
    }
    let size = vec![node("Size", &["S0"], &["Y"], &[])];
    add("TextSize", over(&[(&[2, 3], &WORDS)], size));
}

/// `nodes` over `WORDS`, `[2, 3]`, and over `other`, of the extents `dims`.
fn both(dims: &[i64], other: &[&str], nodes: Vec<Node>) -> Spec {
    over(&[(&[2, 3], &WORDS), (dims, other)], nodes)
}

/// The operators that choose between the elements of two operands.
fn picks(add: &mut impl FnMut(&str, Spec)) {
    let into = |of: Node| vec![of, number("T", &SEEN, "Y")];
    add(
        "TextConcat",
        both(
            &[1, 3],
            &MORE,
            into(node(
                "Concat",
                &["S0", "S1", "S0"],
                &["T"],
                &[("axis", i(0))],
            )),
        ),
    );
    let mut chosen = vec![node("Greater", &["A", "One"], &["C"], &[])];
    chosen.extend(into(node("Where", &["C", "S0", "S1"], &["T"], &[])));
    add(
        "TextWhere",
        both(&[3], &MORE, chosen).inits(&[("One", int64(&[], &[1]))]),
    );
    let places = int64(&[1, 3], &[1, 0, 1]);
    add(
        "TextScatter",
        both(
            &[1, 3],
            &MORE,
            into(node("Scatter", &["S0", "L", "S1"], &["T"], &[])),
        )
        .inits(&[("L", places.clone())])
        .opset(9),
    );
    add(
        "TextScatterElements",
        both(
            &[1, 3],
            &MORE,
            into(node("ScatterElements", &["S0", "L", "S1"], &["T"], &[])),
        )
        .inits(&[("L", places)]),
    );
    add(
        "TextScatterND",
        both(
            &[1, 3],
            &MORE,
            into(node("ScatterND", &["S0", "L", "S1"], &["T"], &[])),
        )
        .inits(&[("L", int64(&[1, 1], &[1]))]),
    );
    // onnxruntime scatters no strings into a cache, so it scatters the places
    // the texts take in `SEEN`.
    let new = ["one", "two"];
    let scattered = |past: &str, update: &str, present: &str| {
        let along = [("axis", i(1))];
        node("TensorScatter", &[past, update, "L"], &[present], &along)
    };
    let at = [("L", int64(&[2], &[2, 0]))];
    add(
        "TextTensorScatter",
        both(&[2, 1], &new, into(scattered("S0", "S1", "T")))
            .inits(&at)
            .opset(24)
            .by(
                &[
                    ("Past", seen_at(&[2, 3], &WORDS)),
                    ("New", seen_at(&[2, 1], &new)),
                    at[0].clone(),
                ],
                vec![scattered("Past", "New", "Y")],
            ),
    );
    let by = [("L", int64(&[4], &[0, 1, 0, 0]))];
    let pad = both(
        &[],
        &["two"],
        into(node("Pad", &["S0", "L", "S1"], &["T"], &[])),
    )
    .inits(&by);
    add("TextPadWith", by_places(pad, "Pad", &by, "two", &[]));
    let mut kept = vec![node("Greater", &["B", "One"], &["C"], &[])];
    kept.extend(into(node(
        "Compress",
        &["S0", "C"],
        &["T"],
        &[("axis", i(1))],
    )));
    add(
        "TextCompress",
        both(&[3], &MORE, kept).inits(&[("One", int64(&[], &[0]))]),
    );
    let one_hot = vec![
        node("OneHot", &["At", "Depth", "S1"], &["T"], &[]),
        number("T", &SEEN, "Y"),
    ];
    add(
        "TextOneHot",
        both(&[2], &["one", "two"], one_hot)
            .inits(&[("At", int64(&[2], &[2, 0])), ("Depth", int64(&[], &[3]))]),
    );
}

/// The operators that compare strings.
fn compared(add: &mut impl FnMut(&str, Spec)) {
    let equal = |dims: &[i64], other: &[&str]| {
        let nodes = vec![
            node("Equal", &["S0", "S1"], &["T"], &[]),
            cast("T", INT64, "Y"),
        ];
        both(dims, other, nodes)
    };
    add("TextEqual", equal(&[3], &["cat", "cat", ""]));
    add("TextEqualScalar", equal(&[], &["cat"]));

    let unique = |output: usize, attrs: Attrs| {
        let mut outputs = ["U", "", "", ""];
        outputs[output] = "T";
        let mut nodes = vec![node("Unique", &["S0"], &outputs, attrs)];
        nodes.push(if output == 0 {
            number("T", &SEEN, "Y")
        } else {
            node("Identity", &["T"], &["Y"], &[])
        });
        over(&[(&[2, 3], &WORDS)], nodes)
    };
    add("TextUnique", unique(0, &[]));
    add("TextUniqueUnsorted", unique(0, &[("sorted", i(0))]));
    add("TextUniqueAlong", unique(0, &[("axis", i(1))]));
    add("TextUniquePlaces", unique(1, &[]));
    add("TextUniqueInverse", unique(2, &[]));
    add("TextUniqueCounts", unique(3, &[]));
    // onnxruntime's own is of floats alone, so it reads the places.
    let contrib = |x: &str| node("com.microsoft.Unique", &[x], &["U", "I", "C"], &[]);
    let places = [("Places", seen_at(&[6], &WORDS))];
    for (name, given, read) in [
        (
            "TextContribUnique",
            number("U", &SEEN, "Y"),
            cast("U", INT64, "Y"),
        ),
        (
            "TextContribUniqueCounts",
            node("Identity", &["C"], &["Y"], &[]),
            node("Identity", &["C"], &["Y"], &[]),
        ),
    ] {
        let kept = over(&[(&[6], &WORDS)], vec![contrib("S0"), given]);
        let nodes = vec![cast("Places", FLOAT, "F"), contrib("F"), read];
        add(name, kept.by(&places, nodes));
    }
}

/// Strings the model holds.
fn held(add: &mut impl FnMut(&str, Spec)) {
    let gathered = |attr: (&'static str, Attr)| {
        let nodes = vec![
            node("Constant", &[], &["H"], &[attr]),
            node("Gather", &["H", "A"], &["T"], &[]),
            number("T", &SEEN, "Y"),
        ];
        beside_texts(Spec::new(&[("A", int64(&[3], &[2, 0, 1]))], nodes)).out(INT64)
    };
    add(
        "TextConstant",
        gathered(("value", text_tensor("V", &[3], &MORE))),
    );
    add("TextConstantList", gathered(("value_strings", strs(&MORE))));
    let nodes = vec![
        node("Constant", &[], &["H"], &[("value_string", s("t"))]),
        node("StringConcat", &["H", "S0"], &["T"], &[]),
        number("T", &["tcat", "tdog", "t", "t鳥", "tox"], "Y"),
    ];
    add("TextConstantOne", over(&[(&[2, 3], &WORDS)], nodes));
}

fn casts_to_texts(add: &mut impl FnMut(&str, Spec)) {
    let written = |x: T, ahead: Option<i32>, seen: &[&str]| {
        let mut nodes = Vec::new();
        if let Some(ty) = ahead {
            nodes.push(cast("A", ty, "N"));
        }
        let given = if ahead.is_some() { "N" } else { "A" };
        nodes.push(cast(given, STRING, "T"));
        nodes.push(number("T", seen, "Y"));
        beside_texts(Spec::new(&[("A", x)], nodes)).out(INT64)
    };
    let whole = [i64::MIN, -1, 0, 7, 1 << 40];
    let spelled = ["-9223372036854775808", "-1", "0", "7", "1099511627776"];
    add(
        "CastIntegerToText",
        written(int64(&[5], &whole), None, &spelled),
    );
    let like = vec![
        node("Constant", &[], &["H"], &[("value_string", s("t"))]),
        node("CastLike", &["A", "H"], &["T"], &[]),
        number("T", &spelled, "Y"),
    ];
    let like = Spec::new(&[("A", int64(&[5], &whole))], like)
        .out(INT64)
        .opset(19);
    add("CastLikeText", beside_texts(like));
    add(
        "CastBoolToText",
        written(int64(&[2], &[0, 3]), Some(BOOL), &["0", "1"]),
    );
    let values = [
        0.5,
        -314.15926,
        1.0,
        0.1,
        1e10,
        1e-7,
        16_777_216.0,
        1e21,
        0.0,
        -0.0,
        3.4e38,
        123_456.79,
        99_999_992.0,
        1e8,
        0.0001,
        0.000_012_345_678_9,
    ];
    let seen = [
        "0.5",
        "-314.15927",
        "1",
        "0.1",
        "1e+10",
        "1e-07",
        "16777216",
        "1e+21",
        "0",
        "-0",
        "3.4e+38",
        "123456.79",
        "99999992",
        "1e+08",
        "9.9999997e-05",
        "1.2345679e-05",
    ];
    add(
        "CastFloatToText",
        written(floats(&[16], &values), None, &seen),
    );
    let edges = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
    add(
        "CastEdgeToText",
        written(floats(&[3], &edges), None, &["NaN", "INF", "-INF"]),
    );
    add(
        "CastHalfToText",
        written(
            floats(&[3], &[0.1, 1.5, 65504.0]),
            Some(FLOAT16),
            &["0.099975586", "1.5", "65504"],
        ),
    );
}

/// The `Cast`s of texts to numbers, and their hashes.
fn casts_of_texts(add: &mut impl FnMut(&str, Spec)) {
    let read = |texts: &[&str], ty: i32, out: i32| {
        let nodes = vec![cast("S0", ty, "N"), cast("N", out, "Y")];
        let count = i64::try_from(texts.len()).unwrap();
        over(&[(&[count], texts)], nodes).out(out)
    };
    let numbers = [
        "3.14", "1000", "1e-5", "1E8", "-0.5", "INF", "+inf", "-INF", "nan",
    ];
    add("CastTextToFloat", read(&numbers, FLOAT, FLOAT));
    add("CastTextToHalf", read(&["0.1", "-2.5"], FLOAT16, FLOAT));
    let whole = ["12", "-7", "0", "9223372036854775807"];
    add("CastTextToInteger", read(&whole, INT64, INT64));
    add("CastTextToInt32", read(&whole[..3], INT32, INT64));
    let like = vec![node("CastLike", &["S0", "Like"], &["Y"], &[])];
    add(
        "CastTextLike",
        over(&[(&[4], &whole)], like)
            .inits(&[("Like", int64(&[1], &[0]))])
            .opset(19),
    );

    let hash = |attrs: Attrs, ty: i32| {
        let nodes = vec![
            node("com.microsoft.MurmurHash3", &["S0"], &["H"], attrs),
            cast("H", ty, "N"),
            cast("N", INT64, "Y"),
        ];
        over(
            &[(&[2, 3], &["cat", "dogs", "", "鳥が飛ぶ", "a", "words"])],
            nodes,
        )
    };
    add("MurmurHash3Text", hash(&[], UINT32));
    add(
        "MurmurHash3TextSigned",
        hash(&[("positive", i(0)), ("seed", i(42))], INT32),
    );
}
