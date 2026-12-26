//! The cases of onnxruntime's gates of low rank and the rotation that
//! normalizes first. It computes none of them on its CPU, so each runs the nodes
//! its definition writes out.

use loam_oracle::model::{BFLOAT16, FLOAT, FLOAT16, INT32, Node, node};

use super::contrib_attention::small;
use super::gate::gating;
use super::{Spec, T, f, float, floats, held_in, i, int64, integers, ints, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    updates(add);
    mixes(add);
    rotations(add);
}

/// `y`, `x` over the root of its mean square and `epsilon` along its last axis.
fn unit(x: &str, epsilon: &str, y: &str) -> [Node; 5] {
    let [square, mean, sum, root] = ["2", "M", "P", "R"].map(|step| format!("{y}{step}"));
    [
        node("Mul", &[x, x], &[&square], &[]),
        node("ReduceMean", &[&square], &[&mean], &[("axes", ints(&[-1]))]),
        node("Add", &[&mean, epsilon], &[&sum], &[]),
        node("Sqrt", &[&sum], &[&root], &[]),
        node("Div", &[x, &root], &[y], &[]),
    ]
}

/// `y`, `x` rounded to `element`.
fn rounded(x: &str, element: i32, y: &str) -> [Node; 2] {
    let held = format!("{y}H");
    [
        node("Cast", &[x], &[&held], &[to(element)]),
        node("Cast", &[&held], &[y], &[to(FLOAT)]),
    ]
}

fn updates(add: &mut impl FnMut(&str, Spec)) {
    let inits = [
        ("SMALL", floats(&[], &[0.03])),
        ("LARGE", floats(&[], &[0.06])),
        ("ONE", floats(&[], &[1.0])),
    ];
    let attrs = [("epsilon", f(0.03)), ("output_norm_epsilon", f(0.06))];
    let mut nodes = [unit("WA", "SMALL", "CUR"), unit("WB", "SMALL", "MSG")].concat();
    nodes.extend([
        node("Concat", &["CUR", "MSG"], &["ROWS"], &[("axis", i(-1))]),
        node("MatMul", &["ROWS", "WC"], &["DOWN"], &[]),
        node("MatMul", &["DOWN", "WD"], &["UP"], &[]),
        node("Split", &["UP"], &["GAIN", "FORGET"], &[("axis", i(-1))]),
        node("Tanh", &["GAIN"], &["GT"], &[]),
        node("Tanh", &["FORGET"], &["FT"], &[]),
        node("Sub", &["ONE", "FT"], &["KEEP"], &[]),
        node("Mul", &["KEEP", "WA"], &["OLD"], &[]),
        node("Mul", &["GT", "WB"], &["NEW"], &[]),
        node("Add", &["OLD", "NEW"], &["BLEND"], &[]),
    ]);
    for normed in [false, true] {
        let mut fed = vec![
            float(&[2, 3, 4]),
            small(&[2, 3, 4]),
            small(&[8, 3]),
            small(&[3, 8]),
        ];
        let mut nodes = nodes.clone();
        if normed {
            fed.push(float(&[4]));
            nodes.extend(unit("BLEND", "LARGE", "UNIT"));
            nodes.push(node("Mul", &["UNIT", "WE"], &["R"], &[]));
        } else {
            nodes.push(node("Identity", &["BLEND"], &["R"], &[]));
        }
        nodes.extend(rounded("R", BFLOAT16, "Y"));
        let name = if normed { "Normed" } else { "" };
        add(
            &format!("GatedLowRankUpdate{name}"),
            held_in(
                gating("GatedLowRankUpdate", fed, &attrs, 0),
                |name| if name == "E" { FLOAT } else { BFLOAT16 },
                &inits,
                &nodes,
            ),
        );
    }
}

/// The nodes of `HyperConnectionLowRankMix` over 2 streams of 3, each step
/// rounded to `element`, whose output `output` is `Y`.
fn mixing_nodes(element: i32, prologue: bool, output: usize) -> Vec<Node> {
    let mut nodes = vec![node("Reshape", &["WA", "APART"], &["AS"], &[])];
    if prologue {
        nodes.extend([
            node("Unsqueeze", &["WH", "LAST"], &["GU"], &[]),
            node("Unsqueeze", &["WG", "AHEAD"], &["BU"], &[]),
            node("Mul", &["GU", "BU"], &["PM"], &[]),
            node("Add", &["AS", "PM"], &["SX"], &[]),
        ]);
        nodes.extend(rounded("SX", element, "S"));
    } else {
        nodes.push(node("Identity", &["AS"], &["S"], &[]));
    }
    if output == 2 {
        nodes.push(node("Reshape", &["S", "ROWS"], &["Y"], &[]));
        return nodes;
    }
    nodes.extend(unit("S", "SMALL", "UNIT"));
    nodes.extend([
        node("Reshape", &["WB", "SCALES"], &["SC"], &[]),
        node("Mul", &["UNIT", "SC"], &["HX"], &[]),
    ]);
    nodes.extend(rounded("HX", element, "HN"));
    nodes.push(node("Reshape", &["HN", "ROWS"], &["HR"], &[]));
    let mut step = |op: &str, inputs: &[&str], y: &str| {
        let exact = format!("{y}X");
        nodes.push(node(op, inputs, &[&exact], &[]));
        nodes.extend(rounded(&exact, element, y));
    };
    if output == 1 {
        step("MatMul", &["HR", "WE"], "INJECT");
        step("Div", &["INJECT", "BY"], "DIVIDED");
        step("Sigmoid", &["DIVIDED"], "OPEN");
        step("Mul", &["OPEN", "TIMES"], "Y");
        return nodes;
    }
    step("MatMul", &["HR", "WC"], "DOWN");
    step("Mul", &["DOWN", "ALPHA"], "Z");
    step("Sigmoid", &["Z"], "SG");
    step("Mul", &["Z", "SG"], "HIDDEN");
    step("MatMul", &["HIDDEN", "WD"], "UP");
    step("Sigmoid", &["UP"], "OPEN");
    nodes.extend([
        node("Reshape", &["OPEN", "APART"], &["GA"], &[]),
        node("Mul", &["HN", "GA"], &["WEIGHED"], &[]),
        node(
            "ReduceSum",
            &["WEIGHED", "AHEAD"],
            &["SUM"],
            &[("keepdims", i(0))],
        ),
        node("Mul", &["SUM", "REDUCED"], &["PRE"], &[]),
    ]);
    nodes.extend(rounded("PRE", element, "Y"));
    nodes
}

fn mixes(add: &mut impl FnMut(&str, Spec)) {
    let inits = [
        ("APART", int64(&[4], &[2, 2, 2, 3])),
        ("ROWS", int64(&[3], &[2, 2, 6])),
        ("SCALES", int64(&[2], &[2, 3])),
        ("LAST", int64(&[1], &[-1])),
        ("AHEAD", int64(&[1], &[-2])),
        ("SMALL", floats(&[], &[0.03])),
        ("ALPHA", floats(&[], &[1.3])),
        ("BY", floats(&[], &[0.7])),
        ("TIMES", floats(&[], &[1.9])),
        ("REDUCED", floats(&[], &[0.6])),
    ];
    let attrs = [
        ("epsilon", f(0.03)),
        ("gate_div", f(0.7)),
        ("gate_mul", f(1.9)),
        ("num_branches", i(2)),
        ("reduction_scale", f(0.6)),
        ("silu_alpha", f(1.3)),
    ];
    for (name, element, prologue, output) in [
        ("", FLOAT, true, 0),
        ("Half", BFLOAT16, true, 0),
        ("Plain", FLOAT16, false, 0),
        ("Gate", FLOAT, false, 1),
        ("GateHalf", BFLOAT16, true, 1),
        ("Streams", FLOAT16, true, 2),
        ("StreamsPlain", FLOAT, false, 2),
    ] {
        let mut fed: Vec<T> = vec![
            float(&[2, 2, 6]),
            float(&[6]),
            small(&[6, 2]),
            small(&[2, 6]),
            small(&[6, 2]),
        ];
        if prologue {
            fed.extend([float(&[2, 2, 3]), small(&[2, 2, 2])]);
        }
        let mut case = gating("HyperConnectionLowRankMix", fed, &attrs, 0);
        let mut outputs = ["O", "P", "Q"].map(String::from)[..=output.max(1)].to_vec();
        outputs[output] = "Y".into();
        case.nodes[0].outputs = outputs;
        let nodes = mixing_nodes(element, prologue, output);
        add(
            &format!("HyperConnectionLowRankMix{name}"),
            held_in(case, |_| element, &inits, &nodes),
        );
    }
}

/// What a case of `RMSNormRotary` asks for beyond the least.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
    /// Every element of a head normalized, rather than all from the second on.
    Whole,
    /// One base position rather than one a token.
    Based,
    /// `flatten_batch`.
    Flat,
    /// The normalized elements as the output checked.
    Normalized,
    /// `use_fp32_arithmetic`.
    Fp32,
    /// `prefill_numerics`.
    Prefill,
    /// `prefill_numerics` fed, set or not, rather than held by the graph.
    Fed,
}

/// A case of `RMSNormRotary` over `[2, 3, 2, 6]` that turns 4 elements of each
/// head.
#[derive(Clone, Copy)]
struct Turned {
    /// The element of the input.
    read: i32,
    /// The element of the tables.
    table: i32,
    /// The element of the output.
    into: i32,
    /// The element the rotation computes in.
    arithmetic: i32,
    asked: &'static [Asked],
}

impl Turned {
    fn asks(&self, what: Asked) -> bool {
        self.asked.contains(&what)
    }

    /// One batch where the documentation does not say how a base counts on
    /// through the batches it flattens.
    fn batches(&self) -> i64 {
        if self.asks(Asked::Based) && self.asks(Asked::Flat) {
            1
        } else {
            2
        }
    }

    /// How many elements of a head are normalized, and from which one on.
    fn slice(&self) -> [i64; 2] {
        if self.asks(Asked::Whole) {
            [6, 0]
        } else {
            [5, 1]
        }
    }

    fn case(&self) -> Spec {
        let [width, start] = self.slice();
        let positions = if self.asks(Asked::Based) {
            int64(&[1], &[1])
        } else {
            self.rows()
        };
        let mut attrs = vec![("epsilon", f(0.03)), ("rotary_embedding_dim", i(4))];
        if start != 0 {
            attrs.extend([("input_start", i(start)), ("input_width", i(width))]);
        }
        for (name, set) in [
            ("flatten_batch", self.asks(Asked::Flat)),
            ("output_fp16", self.into == FLOAT16),
            ("use_fp32_arithmetic", self.asks(Asked::Fp32)),
        ] {
            if set {
                attrs.push((name, i(1)));
            }
        }
        let mut fed = vec![
            ("A", float(&[self.batches(), 3, 2, 6])),
            ("B", float(&[width])),
            ("C", small(&[5, 2])),
            ("D", small(&[5, 2])),
        ];
        let mut operands = vec!["A", "B", "IDS", "C", "D"];
        let mut held = vec![("IDS", positions)];
        if self.asks(Asked::Fed) {
            operands.push("E");
            let prefills = f64::from(u8::from(self.asks(Asked::Prefill)));
            fed.push(("E", floats(&[], &[prefills])));
        } else if self.asks(Asked::Prefill) {
            operands.push("PREFILL");
            held.push(("PREFILL", integers(INT32, &[], &[1])));
        }
        let outputs = if self.asks(Asked::Normalized) {
            vec!["O", "Y"]
        } else {
            vec!["Y"]
        };
        let one = node("com.microsoft.RMSNormRotary", &operands, &outputs, &attrs);
        Spec::new(&fed, vec![one]).inits(&held).microsoft()
    }

    /// The row of the tables that turns each token.
    fn rows(&self) -> T {
        if self.asks(Asked::Based) {
            int64(&[1, 3], &[1, 2, 3])
        } else {
            int64(&[2, 3], &[0, 3, 1, 4, 2, 2])
        }
    }

    /// The nodes that normalize, whose result is `N`.
    fn normalizing(&self) -> Vec<Node> {
        // What is normalized stays in f32 where any of the three is wide.
        let narrow = [self.read, self.table, self.into] == [BFLOAT16; 3];
        let mut nodes = vec![node("Slice", &["WA", "FROM", "TO", "AXIS"], &["X"], &[])];
        nodes.extend(unit("X", "SMALL", "U"));
        // A prefill multiplies by the reciprocal of the root.
        if narrow && self.asks(Asked::Prefill) {
            nodes.pop();
            nodes.push(node("Reciprocal", &["UR"], &["OVER"], &[]));
            nodes.push(node("Mul", &["X", "OVER"], &["U"], &[]));
        }
        nodes.push(node("Mul", &["U", "WB"], &["NX"], &[]));
        nodes.extend(rounded("NX", if narrow { BFLOAT16 } else { FLOAT }, "N"));
        nodes
    }

    /// The nodes that turn `N`, whose result is `Y`.
    fn turning(&self) -> Vec<Node> {
        let mut nodes = vec![node(
            "Split",
            &["N", "PARTS"],
            &["X1", "X2", "REST"],
            &[("axis", i(3))],
        )];
        for (given, y) in [("WC", "COS"), ("WD", "SIN")] {
            let taken = format!("{y}T");
            nodes.push(node("Gather", &[given, "ROWS"], &[&taken], &[]));
            nodes.push(node("Unsqueeze", &[&taken, "HEADS"], &[y], &[]));
        }
        for (op, inputs, y) in [
            ("Mul", ["COS", "X1"], "CA"),
            ("Mul", ["SIN", "X2"], "SB"),
            ("Mul", ["SIN", "X1"], "SA"),
            ("Mul", ["COS", "X2"], "CB"),
            ("Sub", ["CA", "SB"], "RE"),
            ("Add", ["SA", "CB"], "IM"),
        ] {
            let exact = format!("{y}X");
            nodes.push(node(op, &inputs, &[&exact], &[]));
            nodes.extend(rounded(&exact, self.arithmetic, y));
        }
        nodes.extend([
            node(
                "Concat",
                &["RE", "IM", "REST"],
                &["TURNED"],
                &[("axis", i(3))],
            ),
            node("Reshape", &["TURNED", "SHAPE"], &["R"], &[]),
        ]);
        nodes.extend(rounded("R", self.into, "Y"));
        nodes
    }

    fn spec(&self) -> Spec {
        let [width, start] = self.slice();
        let batches = self.batches();
        let shape = if self.asks(Asked::Flat) {
            [1, batches * 3, 2 * width]
        } else {
            [batches, 3, 2 * width]
        };
        let inits = [
            ("ROWS", self.rows()),
            ("SHAPE", int64(&[3], &shape)),
            ("FROM", int64(&[1], &[start])),
            ("TO", int64(&[1], &[6])),
            ("AXIS", int64(&[1], &[3])),
            ("HEADS", int64(&[1], &[2])),
            ("PARTS", int64(&[3], &[2, 2, width - 4])),
            ("SMALL", floats(&[], &[0.03])),
        ];
        let mut nodes = self.normalizing();
        if self.asks(Asked::Normalized) {
            nodes.push(node("Identity", &["N"], &["Y"], &[]));
        } else {
            nodes.extend(self.turning());
        }
        let element = |name: &str| match name {
            "A" => self.read,
            "B" => FLOAT,
            "E" => INT32,
            _ => self.table,
        };
        held_in(self.case(), element, &inits, &nodes)
    }
}

fn rotations(add: &mut impl FnMut(&str, Spec)) {
    let narrow = Turned {
        read: BFLOAT16,
        table: BFLOAT16,
        into: BFLOAT16,
        arithmetic: BFLOAT16,
        asked: &[],
    };
    let wide = Turned {
        arithmetic: FLOAT,
        ..narrow
    };
    let asking = |turned: Turned, asked: &'static [Asked]| Turned { asked, ..turned };
    let half = Turned {
        read: FLOAT16,
        into: FLOAT16,
        ..wide
    };
    let into_half = Turned {
        into: FLOAT16,
        ..wide
    };
    let by_floats = Turned {
        table: FLOAT,
        ..wide
    };
    for (name, turned) in [
        ("", narrow),
        ("Fp32", asking(wide, &[Asked::Fp32])),
        ("Prefill", asking(narrow, &[Asked::Fp32, Asked::Prefill])),
        (
            "PrefillFed",
            asking(narrow, &[Asked::Fp32, Asked::Prefill, Asked::Fed]),
        ),
        ("DecodeFed", asking(wide, &[Asked::Fp32, Asked::Fed])),
        ("Half", asking(half, &[Asked::Based])),
        ("HalfOutput", asking(into_half, &[Asked::Whole])),
        ("Tables", asking(by_floats, &[Asked::Flat])),
        ("Based", asking(narrow, &[Asked::Based, Asked::Flat])),
        ("Normalized", asking(narrow, &[Asked::Normalized])),
        (
            "NormalizedPrefill",
            asking(narrow, &[Asked::Normalized, Asked::Prefill]),
        ),
        ("NormalizedWide", asking(by_floats, &[Asked::Normalized])),
    ] {
        add(&format!("RMSNormRotary{name}"), turned.spec());
    }
}
