//! The cases of the operators on sequences and optionals. A case makes one from
//! the tensors it is fed and reads tensors back out of it.

use loam_oracle::model::{
    Attr, Dim, FLOAT, INT32, INT64, Node, node, sequence_type, tensor_type, value_info,
};

use super::recurrence::region;
use super::{Spec, T, float, i, int32, int64, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    splits(add);
    reads(add);
    edits(add);
    empties(add);
    joins(add);
    maps(add);
    optionals(add);
}

/// `nodes` over a (5, 3) `A` and a (2, 3) `B`, and the initializers `inits`, at
/// the opset from which the operators on optionals take a tensor or a sequence.
fn over(inits: &[(&str, T)], nodes: Vec<Node>) -> Spec {
    Spec::new(&[("A", float(&[5, 3])), ("B", float(&[2, 3]))], nodes)
        .opset(18)
        .inits(inits)
        .counted()
}

/// The sequence `S` of `A`, `B` and `A`.
fn listed() -> Node {
    node("SequenceConstruct", &["A", "B", "A"], &["S"], &[])
}

/// The tensors of `sequence` joined along their first axis, as `Y`.
fn whole(sequence: &str) -> Node {
    node("ConcatFromSequence", &[sequence], &["Y"], &[("axis", i(0))])
}

/// A scalar position.
fn at(position: i64) -> (&'static str, T) {
    ("P", int64(&[], &[position]))
}

fn splits(add: &mut impl FnMut(&str, Spec)) {
    let taken = |inits: &[(&str, T)], inputs: &[&str], axis: i64, position: i64| {
        let mut all = inits.to_vec();
        all.push(at(position));
        over(
            &all,
            vec![
                node("SplitToSequence", inputs, &["S"], &[("axis", i(axis))]),
                node("SequenceAt", &["S", "P"], &["T"], &[]),
                node("Neg", &["T"], &["Y"], &[]),
            ],
        )
    };
    let size = |n: i64| ("L", int64(&[], &[n]));
    let sizes = || ("L", int64(&[3], &[1, 3, 1]));
    add("SplitToSequence", taken(&[size(2)], &["A", "L"], 0, 1));
    add("SplitToSequenceRest", taken(&[size(2)], &["A", "L"], 0, -1));
    add("SplitToSequenceEven", taken(&[size(3)], &["A", "L"], 1, 0));
    add("SplitToSequencePast", taken(&[size(7)], &["A", "L"], -2, 0));
    add("SplitToSequenceSizes", taken(&[sizes()], &["A", "L"], 0, 1));
    let narrow = ("L", int32(&[2], &[1, 2]));
    add("SplitToSequenceInt32", taken(&[narrow], &["A", "L"], -1, 1));
    let none = ("L", int64(&[2], &[0, 5]));
    add("SplitToSequenceNone", taken(&[none], &["A", "L"], 0, 0));
    add("SplitToSequenceUnsized", taken(&[], &["A"], 1, 2));
    // The sizes come from the run.
    add(
        "SplitToSequenceRun",
        Spec::new(
            &[("A", float(&[5, 3])), ("L", int64(&[2], &[4, 1]))],
            vec![
                node("SplitToSequence", &["A", "L"], &["S"], &[]),
                node("SequenceAt", &["S", "P"], &["Y"], &[]),
            ],
        )
        .inits(&[at(0)])
        .counted(),
    );
    let dropped = |inits: &[(&str, T)], inputs: &[&str]| {
        let attrs = [("axis", i(1)), ("keepdims", i(0))];
        over(
            inits,
            vec![node("SplitToSequence", inputs, &["S"], &attrs), whole("S")],
        )
    };
    add("SplitToSequenceDropped", dropped(&[], &["A"]));
    // "If input 'split' is specified, this attribute is ignored." onnxruntime
    // drops the axis, so it runs the operator without the attribute.
    let split = node("SplitToSequence", &["A", "L"], &["S"], &[("axis", i(1))]);
    add(
        "SplitToSequenceSizedDropped",
        dropped(&[("L", int64(&[], &[1]))], &["A", "L"]).by(&[], vec![split, whole("S")]),
    );
}

/// The operators that read a tensor or a count out of a sequence.
fn reads(add: &mut impl FnMut(&str, Spec)) {
    add(
        "SequenceAtBack",
        over(
            &[at(-2)],
            vec![listed(), node("SequenceAt", &["S", "P"], &["Y"], &[])],
        ),
    );
    add(
        "SequenceAtInt32",
        over(
            &[("P", int32(&[], &[1]))],
            vec![listed(), node("SequenceAt", &["S", "P"], &["Y"], &[])],
        ),
    );
    add(
        "SequenceAtRun",
        Spec::new(
            &[
                ("A", float(&[5, 3])),
                ("B", float(&[2, 3])),
                ("P", int64(&[], &[1])),
            ],
            vec![
                listed(),
                node("SequenceAt", &["S", "P"], &["T"], &[]),
                node("Add", &["T", "T"], &["Y"], &[]),
            ],
        )
        .counted(),
    );
    add(
        "SequenceLength",
        over(
            &[],
            vec![listed(), node("SequenceLength", &["S"], &["Y"], &[])],
        )
        .out(INT64),
    );
    add(
        "IdentitySequence",
        over(
            &[],
            vec![listed(), node("Identity", &["S"], &["L"], &[]), whole("L")],
        ),
    );
}

/// The operators that make one sequence of another, at a position or without.
fn edits(add: &mut impl FnMut(&str, Spec)) {
    let mut edited =
        |name: &str, op: &str, tensors: [&str; 2], inputs: &[&str], position: Option<i64>| {
            let inits: Vec<_> = position.map(at).into_iter().collect();
            let mut inputs = inputs.to_vec();
            inputs.extend(position.map(|_| "P"));
            let nodes = vec![
                node("SequenceConstruct", &tensors, &["S"], &[]),
                node(op, &inputs, &["L"], &[]),
                whole("L"),
            ];
            add(name, over(&inits, nodes));
        };
    for (name, position) in [
        ("SequenceInsert", None),
        ("SequenceInsertFront", Some(0)),
        ("SequenceInsertBack", Some(-1)),
        ("SequenceInsertEnd", Some(2)),
    ] {
        edited(name, "SequenceInsert", ["A", "A"], &["S", "B"], position);
    }
    for (name, position) in [
        ("SequenceErase", None),
        ("SequenceEraseFront", Some(0)),
        ("SequenceEraseBack", Some(-2)),
    ] {
        edited(name, "SequenceErase", ["A", "B"], &["S"], position);
    }
}

fn empties(add: &mut impl FnMut(&str, Spec)) {
    add(
        "SequenceEmpty",
        over(
            &[],
            vec![
                node("SequenceEmpty", &[], &["E"], &[]),
                node("SequenceInsert", &["E", "B"], &["F"], &[]),
                node("SequenceInsert", &["F", "A"], &["S"], &[]),
                whole("S"),
            ],
        ),
    );
    add(
        "SequenceEmptyInt64",
        Spec::new(
            &[("A", int64(&[2], &[7, -8]))],
            vec![
                node(
                    "SequenceEmpty",
                    &[],
                    &["E"],
                    &[("dtype", i(i64::from(INT64)))],
                ),
                node("SequenceInsert", &["E", "A"], &["S"], &[]),
                whole("S"),
            ],
        )
        .out(INT64)
        .counted(),
    );
    add(
        "SequenceEmptyLength",
        over(
            &[],
            vec![
                node("SequenceEmpty", &[], &["E"], &[]),
                node("SequenceLength", &["E"], &["Y"], &[]),
            ],
        )
        .out(INT64),
    );
}

fn joins(add: &mut impl FnMut(&str, Spec)) {
    let mut joined = |name: &str, tensors: &[&str], axis: i64, is_new: bool| {
        let attrs = [("axis", i(axis)), ("new_axis", i(i64::from(is_new)))];
        add(
            name,
            over(
                &[],
                vec![
                    node("SequenceConstruct", tensors, &["S"], &[]),
                    node("ConcatFromSequence", &["S"], &["Y"], &attrs),
                ],
            ),
        );
    };
    joined("ConcatFromSequence", &["A", "B", "A"], -2, false);
    joined("ConcatFromSequenceLast", &["A", "A"], 1, false);
    joined("ConcatFromSequenceStacked", &["B", "B"], 0, true);
    joined("ConcatFromSequenceStackedMiddle", &["B", "B", "B"], 1, true);
    joined("ConcatFromSequenceStackedLast", &["B", "B"], -1, true);
    // The pieces differ along another axis than they join along, until all
    // but one are erased.
    add(
        "ConcatFromSequenceRagged",
        over(
            &[at(0)],
            vec![
                node("SequenceConstruct", &["A", "B"], &["S"], &[]),
                node("SequenceErase", &["S", "P"], &["L"], &[]),
                node("ConcatFromSequence", &["L"], &["Y"], &[("axis", i(1))]),
            ],
        ),
    );
}

fn maps(add: &mut impl FnMut(&str, Spec)) {
    // The body `nodes` over matrices of three columns, giving as many.
    let body = |nodes: &[Node], inputs: &[&str], outputs: &[&str]| {
        let named = |names: &[&str], rows: &'static str| -> Vec<_> {
            let dims = [Dim::Param(rows), Dim::Value(3)];
            names
                .iter()
                .map(|n| value_info(n, FLOAT, Some(&dims)))
                .collect()
        };
        (
            "body",
            region("each", nodes, named(inputs, "N"), named(outputs, "M")),
        )
    };
    let negated = node("Neg", &["x"], &["y"], &[]);
    let once = body(&[negated], &["x"], &["y"]);
    add(
        "SequenceMap",
        over(
            &[],
            vec![
                listed(),
                node("SequenceMap", &["S"], &["L"], &[once]),
                whole("L"),
            ],
        )
        .opset(17),
    );
    // A tensor beside the sequence is every sample's, and so is one the body
    // reads around it.
    let joined = |other| node("Concat", &["x", other], &["y"], &[("axis", i(0))]);
    add(
        "SequenceMapTensor",
        over(
            &[],
            vec![
                listed(),
                node(
                    "SequenceMap",
                    &["S", "B"],
                    &["L"],
                    &[body(&[joined("b")], &["x", "b"], &["y"])],
                ),
                whole("L"),
            ],
        ),
    );
    add(
        "SequenceMapAround",
        over(
            &[],
            vec![
                listed(),
                node("Neg", &["B"], &["C"], &[]),
                node(
                    "SequenceMap",
                    &["S"],
                    &["L"],
                    &[body(&[joined("C")], &["x"], &["y"])],
                ),
                whole("L"),
            ],
        ),
    );
    let paired = [
        node("Mul", &["x", "w"], &["y"], &[]),
        node("Sub", &["x", "y"], &["z"], &[]),
    ];
    add(
        "SequenceMapPaired",
        over(
            &[],
            vec![
                listed(),
                node("Neg", &["A"], &["C"], &[]),
                node("SequenceConstruct", &["C", "B", "A"], &["T"], &[]),
                node(
                    "SequenceMap",
                    &["S", "T"],
                    &["L", "K"],
                    &[body(&paired, &["x", "w"], &["y", "z"])],
                ),
                node("ConcatFromSequence", &["L"], &["P"], &[("axis", i(0))]),
                node("ConcatFromSequence", &["K"], &["Q"], &[("axis", i(0))]),
                node("Concat", &["P", "Q"], &["Y"], &[("axis", i(1))]),
            ],
        ),
    );
}

fn optionals(add: &mut impl FnMut(&str, Spec)) {
    let asked = |inits: &[(&str, T)], mut nodes: Vec<Node>, inputs: &[&str]| {
        nodes.extend([
            node("OptionalHasElement", inputs, &["H"], &[]),
            node("Cast", &["H"], &["Y"], &[to(INT64)]),
        ]);
        over(inits, nodes).out(INT64)
    };
    let some = |x: &str| node("Optional", &[x], &["O"], &[]);
    let none = |ty| {
        node(
            "Optional",
            &[],
            &["O"],
            &[("type", Attr::Type(Box::new(ty)))],
        )
    };
    let tensor = || tensor_type(FLOAT, None);
    add("OptionalHasElement", asked(&[], vec![some("A")], &["O"]));
    add(
        "OptionalHasElementNone",
        asked(&[], vec![none(tensor())], &["O"]),
    );
    add(
        "OptionalHasElementNoSequence",
        asked(&[], vec![none(sequence_type(tensor()))], &["O"]),
    );
    let mut built = |name: &str, nodes: Vec<Node>, inputs: &[&str]| {
        let mut case = asked(&[], nodes, inputs);
        case.is_counted = false;
        add(name, case);
    };
    built("OptionalHasElementTensor", vec![], &["A"]);
    built("OptionalHasElementAbsent", vec![], &[]);
    add(
        "OptionalHasElementSequence",
        asked(&[], vec![listed()], &["S"]),
    );
    add(
        "OptionalGetElement",
        over(
            &[],
            vec![
                some("A"),
                node("OptionalGetElement", &["O"], &["G"], &[]),
                node("Neg", &["G"], &["Y"], &[]),
            ],
        ),
    );
    let mut plain = over(
        &[],
        vec![
            node("OptionalGetElement", &["A"], &["G"], &[]),
            node("Neg", &["G"], &["Y"], &[]),
        ],
    );
    plain.is_counted = false;
    add("OptionalGetElementTensor", plain);
    add(
        "OptionalGetElementSequence",
        over(
            &[],
            vec![
                listed(),
                some("S"),
                node("OptionalGetElement", &["O"], &["L"], &[]),
                whole("L"),
            ],
        ),
    );
    add(
        "OptionalGetElementPlainSequence",
        over(
            &[],
            vec![
                listed(),
                node("OptionalGetElement", &["S"], &["L"], &[]),
                whole("L"),
            ],
        ),
    );
    let cast = |x: &str, y: &str, element| node("Cast", &[x], &[y], &[to(element)]);
    add(
        "SequenceConstructInt32",
        over(
            &[],
            vec![
                cast("A", "C", INT32),
                cast("B", "D", INT32),
                node("SequenceConstruct", &["C", "D"], &["S"], &[]),
                node("ConcatFromSequence", &["S"], &["J"], &[("axis", i(0))]),
                cast("J", "Y", INT64),
            ],
        )
        .out(INT64),
    );
}
