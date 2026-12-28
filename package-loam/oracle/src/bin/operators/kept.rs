//! The cases of the operators whose output is as long as a count the run takes.

use loam_oracle::model::{Attr, BOOL, FLOAT, INT32, INT64, node};

use super::{
    Elements, Spec, T, Values, float, floats, i, int64, integers, one, over_halves, s, to,
};

type Attrs<'a> = &'a [(&'static str, Attr)];

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    places(add);
    ranges(add);
    lengths(add);
    slices(add);
    uniques(add);
    several(add);
    boxes(add);
    paths(add);
    paddings(add);
    bifurcations(add);
}

/// `Range` over bounds the run is given.
fn ranges(add: &mut impl FnMut(&str, Spec)) {
    let ranged = |[start, limit, delta]: [T; 3]| {
        Spec::new(
            &[("A", start), ("B", limit), ("C", delta)],
            one("Range", &["A", "B", "C"], &[]),
        )
        .counted()
    };
    let whole = |bounds: [i64; 3]| ranged(bounds.map(|v| int64(&[], &[v]))).out(INT64);
    add("Range", whole([3, 17, 4]));
    add("RangeDown", whole([5, -6, -3]));
    add("RangeNone", whole([4, 2, 1]));
    add(
        "RangeFloat",
        ranged([0.5, 3.0, 0.375].map(|v| floats(&[], &[v]))),
    );
    // Whose operand is an int32, as a list of one the build reads as a scalar.
    let mut narrow = whole([-2, 5, 2]);
    let cast = |x: &str, y: &str| node("Cast", &[x], &[y], &[to(INT32)]);
    narrow.nodes = vec![
        cast("A", "D"),
        cast("B", "E"),
        cast("C", "F"),
        node("Range", &["D", "E", "F"], &["G"], &[]),
        node("Cast", &["G"], &["Y"], &[to(INT64)]),
    ];
    add("RangeInt32", narrow);
    // What the graph computes of a length the run counts is over its axis.
    let mut squares = whole([0, 6, 1]);
    squares.nodes = vec![
        node("Range", &["A", "B", "C"], &["D"], &[]),
        node("Mul", &["D", "D"], &["E"], &[]),
        node("Add", &["E", "D"], &["Y"], &[]),
    ];
    add("RangeRead", squares);
    let hot = Spec::new(
        &[("A", int64(&[4], &[1, 0, -1, 2])), ("B", int64(&[], &[3]))],
        one("OneHot", &["A", "B", "C"], &[]),
    )
    .inits(&[("C", floats(&[2], &[0.25, 2.0]))]);
    add("OneHotFed", hot.counted());
}

/// An operator whose shape, size or count the run is given.
fn lengths(add: &mut impl FnMut(&str, Spec)) {
    let list = |v: &[i64]| int64(&[v.len() as i64], v);
    let fed = |op: &str, a: T, b: &[i64], attrs: Attrs| {
        Spec::new(&[("A", a), ("B", list(b))], one(op, &["A", "B"], attrs)).counted()
    };
    add("ExpandFed", fed("Expand", float(&[3, 1]), &[2, 1, 4], &[]));
    add(
        "ReshapeFed",
        fed("Reshape", float(&[2, 6]), &[3, 2, 2], &[]),
    );
    // Of a target the build knows the ends of.
    let mut joined =
        fed("Reshape", float(&[2, 6]), &[4], &[]).inits(&[("K", list(&[1])), ("L", list(&[-1]))]);
    joined.nodes = vec![
        node("Cast", &["B"], &["N"], &[to(INT32)]),
        node("Cast", &["N"], &["M"], &[to(INT64)]),
        node("Concat", &["K", "M", "L"], &["T"], &[("axis", i(0))]),
        node("Reshape", &["A", "T"], &["Y"], &[]),
    ];
    add("ReshapeFedInferred", joined);
    add("TileFed", fed("Tile", float(&[2, 3]), &[2, 3], &[]));
    let mut largest = fed("TopK", float(&[3, 5]), &[2], &[]);
    largest.nodes = vec![node("TopK", &["A", "B"], &["Y", "I"], &[])];
    add("TopKFed", largest);
    let mut halves = fed("Split", float(&[2, 5]), &[2, 3], &[]);
    halves.nodes = vec![node("Split", &["A", "B"], &["Z", "Y"], &[("axis", i(1))])];
    add("SplitFed", halves);
    let padded = |op: &str, attrs: Attrs| fed(op, float(&[2, 3]), &[1, 0, 0, 2], attrs);
    add("PadFed", padded("Pad", &[("mode", s("reflect"))]));
    // Of the counts as one row, "a 2D tensor of shape [1, 2 * input_rank]".
    let mut row = padded("com.microsoft.Pad", &[]).microsoft();
    row.inputs[1].1 = int64(&[1, 4], &[1, 0, 0, 2]);
    add("ContribPadFed", row);
    add(
        "ConstantOfShapeFed",
        Spec::new(&[("B", list(&[2, 3]))], one("ConstantOfShape", &["B"], &[])).counted(),
    );
    // One axis is cropped by an odd count and one padded by another.
    add(
        "CenterCropPadFed",
        fed("CenterCropPad", float(&[5, 2]), &[2, 5], &[]).opset(18),
    );
    add(
        "AffineGridFed",
        fed("AffineGrid", float(&[2, 2, 3]), &[2, 1, 3, 4], &[]).opset(20),
    );
    let resized = Spec::new(
        &[("A", float(&[1, 1, 2, 3])), ("B", list(&[1, 1, 5, 2]))],
        one("Resize", &["A", "", "", "B"], &[("mode", s("linear"))]),
    );
    add("ResizeFed", resized.counted());

    // `bounds` are the starts and the ends, of which `known` are the build's.
    let cut = |bounds: [&[i64]; 2], axes: &[i64], steps: &[i64], known: Option<usize>| {
        let [starts, ends] = bounds.map(list);
        let mut given = vec![("A", float(&[4, 5])), ("B", starts), ("C", ends)];
        let mut inits = vec![("X", list(axes)), ("S", list(steps))];
        if let Some(at) = known {
            inits.push(given.remove(at + 1));
        }
        Spec::new(&given, one("Slice", &["A", "B", "C", "X", "S"], &[]))
            .inits(&inits)
            .counted()
    };
    add("SliceFed", cut([&[1, 0], &[3, 4]], &[0, 1], &[1, 1], None));
    add(
        "SliceFedSteps",
        cut([&[-1, -4], &[0, 9]], &[1, 0], &[-2, 3], None),
    );
    add("SliceFedNone", cut([&[3], &[1]], &[1], &[1], None));
    add(
        "SliceFedStarts",
        cut([&[-2], &[i64::MAX]], &[1], &[1], Some(1)),
    );
    add(
        "SliceFedReversed",
        cut([&[9], &[i64::MIN]], &[1], &[-1], Some(1)),
    );
    add("SliceFedEnds", cut([&[1], &[-1]], &[0], &[1], Some(0)));
}

/// `NonZero` of every rank a coordinate is read at.
fn places(add: &mut impl FnMut(&str, Spec)) {
    let found = |x: T| {
        Spec::new(&[("A", x)], one("NonZero", &["A"], &[]))
            .out(INT64)
            .counted()
    };
    add("NonZero", found(float(&[3, 5])));
    add("NonZeroList", found(floats(&[4], &[0.0, 2.0, -0.0, 0.5])));
    add("NonZeroBlock", found(float(&[2, 7, 2])));
    add("NonZeroNone", found(floats(&[2, 2], &[0.0; 4])));
    // "For scalar input, NonZero produces output shape (0, N) instead of
    // (1, N)", which is what onnxruntime gives.
    let scalar = found(floats(&[], &[3.0]));
    add(
        "NonZeroScalar",
        scalar.exact(|_, _| Values {
            dims: vec![0, 1],
            data: Elements::Int(Vec::new()),
        }),
    );
    let whole = [0, 5, 0, -1 << 40, 0, 1];
    add("NonZeroInt64", found(int64(&[2, 3], &whole)));
    let mut bools = found(int64(&[2, 3], &whole));
    bools.nodes = vec![
        node("Cast", &["A"], &["B"], &[to(BOOL)]),
        node("NonZero", &["B"], &["Y"], &[]),
    ];
    add("NonZeroBool", bools);
    // The build knows the operand, so it counts it.
    let known = Spec::new(
        &[("A", float(&[2, 2]))],
        vec![
            node("NonZero", &["K"], &["N"], &[]),
            node("Transpose", &["N"], &["P"], &[]),
            node("GatherND", &["A", "P"], &["Y"], &[]),
        ],
    )
    .inits(&[("K", int64(&[2, 2], &[1, 0, 1, 1]))]);
    add("NonZeroKnown", known);
}

/// `Compress` along `axis` by the bools of `kept`, fed as int64.
fn selected(x: T, kept: &[i64], axis: Option<i64>) -> Spec {
    let attrs: Vec<(&str, Attr)> = axis.map(|a| ("axis", i(a))).into_iter().collect();
    Spec::new(
        &[("A", x), ("C", int64(&[kept.len() as i64], kept))],
        vec![
            node("Cast", &["C"], &["B"], &[to(BOOL)]),
            node("Compress", &["A", "B"], &["Y"], &attrs),
        ],
    )
    .counted()
}

fn slices(add: &mut impl FnMut(&str, Spec)) {
    let block = || float(&[3, 4, 2]);
    add("Compress", selected(block(), &[1, 0, 1], Some(0)));
    add("CompressMiddle", selected(block(), &[0, 1, 1, 0], Some(1)));
    add("CompressLast", selected(block(), &[0, 1], Some(-1)));
    add("CompressShort", selected(block(), &[0, 1, 1], Some(1)));
    add("CompressNone", selected(block(), &[0, 0, 0], Some(0)));
    add("CompressAll", selected(block(), &[1, 1, 1], Some(0)));
    let some = [0, 1, 1, 0, 0, 1, 0, 1, 1];
    add("CompressFlattened", selected(block(), &some, None));
    let known = Spec::new(
        &[("A", block())],
        one("Compress", &["A", "K"], &[("axis", i(1))]),
    )
    .inits(&[("K", integers(BOOL, &[4], &[1, 0, 0, 1]))]);
    add("CompressKnown", known.clone());
    add("CompressKnownHalf", over_halves(known, &["A"]));
}

/// Output `output` of `op`, `Unique` of `x`.
fn distinct(op: &str, x: T, attrs: Attrs, output: usize) -> Spec {
    // onnxruntime names no fewer than all three of its own.
    let mut outputs = vec!["U", "J", "K", "L"];
    outputs.truncate(if op == "Unique" { output + 1 } else { 3 });
    outputs[output] = "Y";
    let out = if output == 0 { x.ty } else { INT64 };
    let case = Spec::new(&[("A", x)], vec![node(op, &["A"], &outputs, attrs)]).out(out);
    // What each element is among the unique ones is as long as the input.
    if output == if op == "Unique" { 2 } else { 1 } {
        return case;
    }
    case.counted()
}

fn uniques(add: &mut impl FnMut(&str, Spec)) {
    let list = || floats(&[8], &[2.0, 1.0, 1.0, 3.0, -4.0, 3.0, 2.0, 1.0]);
    // Rows 0 and 2 are one, and row 3 differs from them in its last element.
    let table = || {
        floats(
            &[4, 3],
            &[1.0, 0.0, 2.0, 1.0, -1.0, 5.0, 1.0, 0.0, 2.0, 1.0, 0.0, 1.0],
        )
    };
    let order = [("sorted", i(0))];
    let row = [("axis", i(0))];
    let row_order = [("axis", i(0)), ("sorted", i(0))];
    let column = [("axis", i(-1))];
    for (output, part) in ["", "Places", "Inverse", "Counts"].into_iter().enumerate() {
        let mut each = |name: &str, x: T, attrs: Attrs| {
            add(
                &format!("Unique{name}{part}"),
                distinct("Unique", x, attrs, output),
            );
        };
        each("", list(), &[]);
        each("InOrder", list(), &order);
        each("Rows", table(), &row);
        each("RowsInOrder", table(), &row_order);
        each("Columns", table(), &column);
    }
    add("UniqueTable", distinct("Unique", table(), &[], 0));
    add(
        "UniqueListAxis",
        distinct("Unique", int64(&[5], &[7, 7, -1, 7, 0]), &row, 0),
    );
    // Slices of two axes each.
    let blocks: Vec<f64> = [1, 1, 0, 1, 2, 1, 0, 1, 1, 1, 0, 1, 2, 1, 0, 1]
        .map(f64::from)
        .to_vec();
    add(
        "UniqueBlocks",
        distinct("Unique", floats(&[2, 4, 2], &blocks), &[("axis", i(1))], 0),
    );
    for (output, part) in ["", "Inverse", "Counts"].into_iter().enumerate() {
        add(
            &format!("ContribUnique{part}"),
            distinct("com.microsoft.Unique", list(), &[], output).microsoft(),
        );
    }
}

/// Passes that count more than once, and that read what one counted beside what
/// came before it.
fn several(add: &mut impl FnMut(&str, Spec)) {
    // A length counted among those another count left.
    let twice = Spec::new(
        &[("A", floats(&[6], &[3.0, -1.0, 0.0, 2.0, -5.0, 1.0]))],
        vec![
            node("Greater", &["A", "ZERO"], &["P"], &[]),
            node("Compress", &["A", "P"], &["B"], &[]),
            node("Mul", &["B", "W"], &["C"], &[]),
            node("Less", &["C", "FIVE"], &["Q"], &[]),
            node("Compress", &["C", "Q"], &["Y"], &[]),
        ],
    )
    .inits(&[
        ("ZERO", floats(&[], &[0.0])),
        ("W", floats(&[1], &[2.0])),
        ("FIVE", floats(&[], &[5.0])),
    ]);
    add("CompressTwice", twice.counted());
    // Two lengths of one pass, one read by its extent alone.
    let both = Spec::new(
        &[("A", float(&[2, 3]))],
        vec![
            node("NonZero", &["A"], &["N"], &[]),
            node("Shape", &["N"], &["S"], &[]),
            node("Unique", &["A"], &["U"], &[]),
            node("Shape", &["U"], &["R"], &[]),
            node("Concat", &["S", "R"], &["Y"], &[("axis", i(0))]),
        ],
    )
    .out(INT64);
    add("CountedExtents", both.counted());
    // What is kept meets a weight, and an operand of the first pass.
    let weighed = Spec::new(
        &[
            ("A", float(&[4, 3])),
            ("C", int64(&[4], &[1, 0, 1, 1])),
            ("D", float(&[2])),
        ],
        vec![
            node("Cast", &["C"], &["B"], &[to(BOOL)]),
            node("Compress", &["A", "B"], &["K"], &[("axis", i(0))]),
            node("MatMul", &["K", "W"], &["M"], &[]),
            node("Add", &["M", "D"], &["Y"], &[]),
        ],
    )
    .inits(&[("W", floats(&[3, 2], &[1.0, 2.0, -1.0, 0.5, 3.0, -2.0]))]);
    add("CompressWeighed", weighed.counted());
}

/// Six boxes in two groups, by their corners, and one apart.
const CORNERS: [f64; 24] = [
    0.0, 0.0, 1.0, 1.0, 0.0, 0.125, 1.0, 1.125, 0.0, -0.125, 1.0, 0.875, 0.0, 10.0, 1.0, 11.0, 0.0,
    10.125, 1.0, 11.125, 0.0, 100.0, 1.0, 101.0,
];

struct Suppressed {
    boxes: T,
    scores: T,
    most: Option<i64>,
    overlap: Option<f64>,
    least: Option<f64>,
    centered: bool,
}

impl Suppressed {
    fn case(self) -> Spec {
        let mut inits = Vec::new();
        let mut operands = vec!["A", "S"];
        if let Some(most) = self.most {
            inits.push(("M", int64(&[1], &[most])));
        }
        if let Some(overlap) = self.overlap {
            inits.push(("O", floats(&[1], &[overlap])));
        }
        if let Some(least) = self.least {
            inits.push(("L", floats(&[1], &[least])));
        }
        for name in ["M", "O", "L"] {
            let is_given = inits.iter().any(|(n, _)| *n == name);
            operands.push(if is_given { name } else { "" });
        }
        while operands.last() == Some(&"") {
            operands.pop();
        }
        let attrs: Vec<(&str, Attr)> = if self.centered {
            vec![("center_point_box", i(1))]
        } else {
            Vec::new()
        };
        Spec::new(
            &[("A", self.boxes), ("S", self.scores)],
            one("NonMaxSuppression", &operands, &attrs),
        )
        .inits(&inits)
        .out(INT64)
        .counted()
    }
}

fn boxes(add: &mut impl FnMut(&str, Spec)) {
    let one_class = || Suppressed {
        boxes: floats(&[1, 6, 4], &CORNERS),
        scores: floats(&[1, 1, 6], &[0.875, 0.75, 0.625, 0.9375, 0.5, 0.25]),
        most: Some(3),
        overlap: Some(0.5),
        least: Some(0.125),
        centered: false,
    };
    add("NonMaxSuppression", one_class().case());
    add(
        "NonMaxSuppressionMost",
        Suppressed {
            most: Some(2),
            ..one_class()
        }
        .case(),
    );
    // The last score is below the least, and no other.
    add(
        "NonMaxSuppressionScored",
        Suppressed {
            least: Some(0.375),
            ..one_class()
        }
        .case(),
    );
    add(
        "NonMaxSuppressionDefaults",
        Suppressed {
            overlap: None,
            least: None,
            ..one_class()
        }
        .case(),
    );
    add(
        "NonMaxSuppressionNone",
        Suppressed {
            most: None,
            ..one_class()
        }
        .case(),
    );
    // Boxes 0 and 1 overlap by 7/9, and by a half where one is as wide again.
    let exactly: Vec<f64> = [0, 0, 1, 2, 0, 0, 1, 1, 5, 5, 6, 6].map(f64::from).to_vec();
    add(
        "NonMaxSuppressionExactly",
        Suppressed {
            boxes: floats(&[1, 3, 4], &exactly),
            scores: floats(&[1, 1, 3], &[0.5, 0.75, 0.25]),
            ..one_class()
        }
        .case(),
    );
    // Each box's corners the other way round.
    let flipped: Vec<f64> = CORNERS
        .chunks(4)
        .flat_map(|b| [b[2], b[1], b[0], b[3]])
        .collect();
    add(
        "NonMaxSuppressionFlipped",
        Suppressed {
            boxes: floats(&[1, 6, 4], &flipped),
            ..one_class()
        }
        .case(),
    );
    let centers: Vec<f64> = CORNERS
        .chunks(4)
        .flat_map(|b| {
            [
                f64::midpoint(b[1], b[3]),
                f64::midpoint(b[0], b[2]),
                b[3] - b[1],
                b[2] - b[0],
            ]
        })
        .collect();
    add(
        "NonMaxSuppressionCentered",
        Suppressed {
            boxes: floats(&[1, 6, 4], &centers),
            centered: true,
            ..one_class()
        }
        .case(),
    );
    // Two batches of two classes, with equal scores among them.
    let shifted: Vec<f64> = CORNERS.iter().map(|c| c * 0.5).collect();
    let scores = [
        0.875, 0.75, 0.625, 0.9375, 0.5, 0.25, 0.25, 0.5, 0.75, 0.5, 0.875, 0.75, 0.5, 0.5, 0.5,
        0.5, 0.5, 0.5, 0.0, 0.0, 0.75, 0.0, 0.0, 0.0,
    ];
    add(
        "NonMaxSuppressionBatches",
        Suppressed {
            boxes: floats(&[2, 6, 4], &[CORNERS.to_vec(), shifted].concat()),
            scores: floats(&[2, 2, 6], &scores),
            ..one_class()
        }
        .case(),
    );
}

/// `DynamicTimeWarping`, its int32 path cast to int64.
fn paths(add: &mut impl FnMut(&str, Spec)) {
    let path = |x: T| {
        Spec::new(
            &[("A", x)],
            vec![
                node("com.microsoft.DynamicTimeWarping", &["A"], &["P"], &[]),
                node("Cast", &["P"], &["Y"], &[to(INT64)]),
            ],
        )
        .microsoft()
        .out(INT64)
        .counted()
    };
    let cost = |rows: i64, columns: i64, step: i64, over: i64| -> Vec<f64> {
        (0..rows * columns)
            .map(|k| ((k * step + k / 3) % over) as f64)
            .collect()
    };
    add(
        "DynamicTimeWarping",
        path(floats(&[4, 6], &cost(4, 6, 7, 11))),
    );
    add(
        "DynamicTimeWarpingTall",
        path(floats(&[7, 3], &cost(7, 3, 5, 13))),
    );
    add(
        "DynamicTimeWarpingBatch",
        path(floats(&[1, 5, 5], &cost(5, 5, 3, 7))),
    );
    add(
        "DynamicTimeWarpingTies",
        path(floats(&[5, 6], &cost(5, 6, 1, 2))),
    );
    // Of equal paths, which the documentation does not choose between.
    add("DynamicTimeWarpingFlat", path(floats(&[4, 6], &[1.0; 24])));
    // "The lowest cost among all paths" is 6 here. onnxruntime's path has 8
    // points of 1 each.
    add(
        "DynamicTimeWarpingFlatTall",
        path(floats(&[6, 4], &[1.0; 24])).exact(|_, _| Values {
            dims: vec![2, 6],
            data: Elements::Int(vec![0, 1, 2, 3, 4, 5, 0, 0, 0, 1, 2, 3]),
        }),
    );
    add(
        "DynamicTimeWarpingAround",
        path(floats(
            &[3, 3],
            &[0.0, 0.0, 0.0, 0.0, 5.0, 0.0, 0.0, 0.0, 0.0],
        )),
    );
    add("DynamicTimeWarpingOne", path(floats(&[1, 1], &[2.0])));
    add(
        "DynamicTimeWarpingRow",
        path(floats(&[1, 4], &[1.0, 0.0, 2.0, 1.0])),
    );
}

/// `RemovePadding` of three sequences of 4, which the oracle writes by where a
/// step is before its sequence's count.
fn paddings(add: &mut impl FnMut(&str, Spec)) {
    let counts = [3, 1, 4];
    let part = |output: usize| {
        let mut outputs = ["O", "F", "E", "M"];
        outputs[output] = "P";
        let element = if output == 0 { FLOAT } else { INT64 };
        Spec::new(
            &[("A", float(&[3, 4, 2])), ("N", int64(&[3], &counts))],
            vec![
                node("Cast", &["N"], &["C"], &[to(INT32)]),
                node("com.microsoft.RemovePadding", &["A", "C"], &outputs, &[]),
                node("Cast", &["P"], &["Y"], &[to(element)]),
            ],
        )
        .microsoft()
        .out(element)
    };
    let kept: Vec<i64> = counts
        .iter()
        .flat_map(|n| (0..4).map(move |s| i64::from(s < *n)))
        .collect();
    let rows = ("ROWS", int64(&[2], &[-1, 2]));
    add(
        "RemovePadding",
        part(0).counted().by(
            &[rows, ("KEPT", integers(BOOL, &[12], &kept))],
            vec![
                node("Reshape", &["A", "ROWS"], &["R"], &[]),
                node("Compress", &["R", "KEPT"], &["Y"], &[("axis", i(0))]),
            ],
        ),
    );
    for (output, name, dims, values) in [
        (
            1,
            "Offsets",
            &[3, 4][..],
            &[0, 1, 2, 4, 8, 9, 10, 11, 3, 5, 6, 7][..],
        ),
        (2, "Ends", &[4], &[0, 3, 4, 8]),
        (3, "Longest", &[1], &[4]),
    ] {
        let known = [("K", int64(dims, values))];
        add(
            &format!("RemovePadding{name}"),
            part(output).by(&known, one("Identity", &["K"], &[])),
        );
    }
}

/// Output `output` of `BifurcationDetector` after `current`, whose predicted
/// tokens follow the place `from` of the source.
fn bifurcated(
    source: &[i64],
    current: &[i64],
    predicted: Option<(i64, &[i64])>,
    output: usize,
    attrs: Attrs,
) -> Spec {
    let list = |v: &[i64]| int64(&[v.len() as i64], v);
    let from = predicted.map_or(0, |(from, _)| from);
    let mut inputs = vec![
        ("A", list(source)),
        ("C", list(current)),
        ("F", list(&[from])),
    ];
    if let Some((_, tokens)) = predicted {
        inputs.push(("P", list(tokens)));
    }
    let names: Vec<&str> = inputs.iter().map(|(n, _)| *n).collect();
    let outputs = [["Y", "Z"], ["Z", "Y"]][output];
    let op = "com.microsoft.BifurcationDetector";
    let case = Spec::new(&inputs, vec![node(op, &names, &outputs, attrs)])
        .microsoft()
        .out(INT64);
    // Only the predicted tokens it keeps are counted.
    if predicted.is_some() {
        case.counted()
    } else {
        case
    }
}

fn bifurcations(add: &mut impl FnMut(&str, Spec)) {
    let source = [10, 11, 12, 13, 14, 15, 12, 17];
    let whole = [10, 11, 12, 13, 14, 15, 12, 17, 99];
    let mut parted = whole;
    parted[3] = 50;
    let tokens = |predicted: &[i64], from: i64| {
        bifurcated(&source, &[1, 2], Some((from, predicted)), 0, &[])
    };
    add("Bifurcation", tokens(&parted, 0));
    add("BifurcationWhole", tokens(&whole, 0));
    add("BifurcationFrom", tokens(&[15, 13, 17, 99], 5));
    add("BifurcationAtOnce", tokens(&[16, 12, 17, 99], 5));
    add("BifurcationEnd", tokens(&[16], 8));
    add(
        "BifurcationNoSource",
        bifurcated(&[], &[1], Some((0, &[4])), 0, &[]),
    );
    add(
        "BifurcationUnpredicted",
        bifurcated(&source, &[1, 2], None, 0, &[]),
    );
    // The predicted 13 is kept, and the source holds it once.
    add(
        "BifurcationMatch",
        bifurcated(&source, &[1], Some((5, &[15, 13, 17, 99])), 1, &[]),
    );
    let sizes = |least: i64, most: i64| [("min_ngram_size", i(least)), ("max_ngram_size", i(most))];
    let again = [1, 2, 3, 4, 9, 2, 3, 4];
    let mut found = |name: &str, source: &[i64], last: &[i64], attrs: Attrs| {
        add(
            &format!("Bifurcation{name}"),
            bifurcated(source, last, None, 1, attrs),
        );
    };
    // 12 is in the source twice, and after 15 once.
    found("Longer", &source, &[15, 12], &sizes(1, 3));
    found("Shorter", &source, &[15, 12], &sizes(1, 1));
    found("Least", &source, &[9, 13], &sizes(2, 3));
    found("Missing", &source, &[1, 2], &sizes(1, 3));
    found("Most", &again, &[1, 2, 3, 4], &sizes(4, 4));
    // Three tokens find two matches, and four, past the default, would find one.
    found("DefaultMost", &again, &[1, 2, 3, 4], &[]);
    found("Defaults", &source, &[14], &[]);
    found("NoTokens", &source, &[], &sizes(1, 2));
}
