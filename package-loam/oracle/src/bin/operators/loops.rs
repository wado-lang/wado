//! The cases of `Loop`. A body takes the number of the run `n`, the condition
//! `c` and what it carries, and gives the condition `d`, what the next run
//! takes and a slice of each other output.

use loam_oracle::model::{
    Attr, BOOL, Dim, FLOAT, INT64, Node, node, sequence_type, tensor_type, value_info,
};
use loam_oracle::onnx::ValueInfoProto;

use super::recurrence::region;
use super::{Spec, T, float, floats, i, int64, integers, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    counted(add);
    stopped(add);
    unasked(add);
    changing(add);
}

/// A tensor of rank 2 whose lengths nothing states.
fn open(name: &str) -> ValueInfoProto {
    value_info(name, FLOAT, None)
}

fn scalar(name: &str, element: i32) -> ValueInfoProto {
    value_info(name, element, Some(&[]))
}

/// The body `nodes`, which takes `carried` and gives `given`.
fn body(
    nodes: &[Node],
    carried: Vec<ValueInfoProto>,
    given: Vec<ValueInfoProto>,
) -> (&'static str, Attr) {
    let mut inputs = vec![scalar("n", INT64), scalar("c", BOOL)];
    inputs.extend(carried);
    let mut outputs = vec![scalar("d", BOOL)];
    outputs.extend(given);
    ("body", region("run", nodes, inputs, outputs))
}

/// The condition a body takes, given as it is.
fn kept() -> Node {
    node("Identity", &["c"], &["d"], &[])
}

/// A (2, 3) matrix, as `A` and `B` are.
fn matrix(name: &str) -> ValueInfoProto {
    value_info(name, FLOAT, Some(&[Dim::Value(2), Dim::Value(3)]))
}

/// A body that adds `A`, which it reads around it, to the matrix `s`, and gives
/// the sum less the number of the run too.
fn summing(condition: &[Node]) -> (&'static str, Attr) {
    let mut nodes = vec![
        node("Add", &["s", "A"], &["t"], &[]),
        node("Cast", &["n"], &["f"], &[to(FLOAT)]),
        node("Sub", &["t", "f"], &["p"], &[]),
    ];
    nodes.extend_from_slice(condition);
    body(&nodes, vec![matrix("s")], vec![matrix("t"), matrix("p")])
}

/// The loop of `held` that runs `inputs`, a trip count and a condition, over
/// `B`, and gives `outputs`: the last sum, and a slice of each run.
fn over(
    fed: &[(&str, T)],
    inits: &[(&str, T)],
    inputs: [&str; 2],
    outputs: &[&str],
    held: (&'static str, Attr),
) -> Spec {
    let mut all = vec![("A", float(&[2, 3])), ("B", float(&[2, 3]))];
    all.extend_from_slice(fed);
    let [count, condition] = inputs;
    Spec::new(
        &all,
        vec![node("Loop", &[count, condition, "B"], outputs, &[held])],
    )
    .opset(16)
    .inits(inits)
}

/// A trip count.
fn trips(count: i64) -> [(&'static str, T); 1] {
    [("M", int64(&[], &[count]))]
}

/// A condition.
fn asked(holds: bool) -> [(&'static str, T); 1] {
    [("C", integers(BOOL, &[], &[i64::from(holds)]))]
}

/// Loops that end by their count.
fn counted(add: &mut impl FnMut(&str, Spec)) {
    let always = || summing(&[kept()]);
    let known = |outputs: &[&str]| {
        let inits = [trips(3), asked(true)].concat();
        over(&[], &inits, ["M", "C"], outputs, always())
    };
    add("Loop", known(&["F", "Y"]));
    add("LoopLast", known(&["Y", "P"]));
    let run = |count: i64, outputs: &[&str]| {
        over(&trips(count), &asked(true), ["M", "C"], outputs, always()).counted()
    };
    add("LoopRun", run(3, &["F", "Y"]));
    add("LoopRunLast", run(2, &["Y", "P"]));
    add("LoopNone", run(0, &["F", "Y"]));
    add("LoopNoneLast", run(0, &["Y", "P"]));
    add("LoopNegative", run(-2, &["F", "Y"]));
    add("LoopKnownNone", {
        let inits = [trips(0), asked(true)].concat();
        over(&[], &inits, ["M", "C"], &["F", "Y"], always())
    });
    add(
        "LoopCountList",
        over(
            &[("M", int64(&[1], &[3]))],
            &asked(true),
            ["M", "C"],
            &["F", "Y"],
            always(),
        )
        .counted(),
    );
    // Fibonacci numbers, each run handing on the last two.
    let next = [
        node("Add", &["a", "b"], &["e"], &[]),
        node("Identity", &["b"], &["g"], &[]),
        kept(),
    ];
    let whole = |name| scalar(name, INT64);
    let pair = body(
        &next,
        vec![whole("a"), whole("b")],
        vec![whole("g"), whole("e")],
    );
    add(
        "LoopInt64",
        Spec::new(
            &[("M", int64(&[], &[7]))],
            vec![node("Loop", &["M", "", "I", "J"], &["G", "Y"], &[pair])],
        )
        .opset(16)
        .inits(&[("I", int64(&[], &[0])), ("J", int64(&[], &[1]))])
        .out(INT64)
        .counted(),
    );
    // Each run of a loop runs one of its own over what it carries.
    let inner = [
        node("Mul", &["u", "A"], &["v"], &[]),
        node("Identity", &["k"], &["l"], &[]),
    ];
    let inner = region(
        "inner",
        &inner,
        vec![scalar("m", INT64), scalar("k", BOOL), matrix("u")],
        vec![scalar("l", BOOL), matrix("v")],
    );
    let nested = body(
        &[
            node("Loop", &["n", "", "s"], &["t"], &[("body", inner)]),
            kept(),
        ],
        vec![matrix("s")],
        vec![matrix("t")],
    );
    add(
        "LoopNested",
        over(&trips(3), &[], ["M", ""], &["Y"], nested).counted(),
    );
}

/// Loops that end by their condition.
fn stopped(add: &mut impl FnMut(&str, Spec)) {
    // Until the number of the run reaches 2.
    let two = [("T", int64(&[], &[2]))];
    let until = || summing(&[node("Less", &["n", "T"], &["d"], &[])]);
    let named = |fed: &[(&str, T)], given: &[(&str, T)], inputs, outputs: &[&str]| {
        let inits = [&two, given].concat();
        over(fed, &inits, inputs, outputs, until()).counted()
    };
    add(
        "LoopWhile",
        named(&[], &asked(true), ["", "C"], &["F", "Y"]),
    );
    add(
        "LoopWhileLast",
        named(&[], &asked(true), ["", "C"], &["Y", "P"]),
    );
    add(
        "LoopNever",
        named(&[], &asked(false), ["", "C"], &["F", "Y"]),
    );
    for (name, count) in [("LoopStopped", 9), ("LoopStoppedByCount", 2)] {
        add(
            name,
            named(&trips(count), &asked(true), ["M", "C"], &["F", "Y"]),
        );
    }
    // The condition comes from the run.
    let mut fed = over(
        &[("Q", int64(&[], &[1]))],
        &two,
        ["", "C"],
        &["F", "Y"],
        until(),
    )
    .counted();
    fed.nodes
        .insert(0, node("Cast", &["Q"], &["C"], &[to(BOOL)]));
    add("LoopWhileRun", fed);
}

/// Loops given no condition, which "ignore" the one their body gives.
/// onnxruntime ends such a loop at the first that is false, so it runs the loop
/// whose condition always holds.
fn unasked(add: &mut impl FnMut(&str, Spec)) {
    let always = |held| vec![node("Loop", &["M", "", "B"], &["F", "Y"], &[held])];
    let first = node("Less", &["n", "T"], &["d"], &[]);
    let one = [("T", int64(&[], &[1]))];
    add(
        "LoopUnasked",
        over(&trips(3), &one, ["M", ""], &["F", "Y"], summing(&[first]))
            .counted()
            .by(&[], always(summing(&[kept()]))),
    );
    // The body reads the condition the run before it gave, which the loop
    // onnxruntime runs carries beside the one it asks for.
    let read = |taken: &str, given: &str| {
        vec![
            node("Add", &["s", "A"], &["t"], &[]),
            node("Where", &[taken, "t", "s"], &["p"], &[]),
            node("Less", &["n", "T"], &[given], &[]),
        ]
    };
    let mut carrying = read("e", "g");
    carrying.push(kept());
    let carrying = body(
        &carrying,
        vec![matrix("s"), scalar("e", BOOL)],
        vec![matrix("t"), scalar("g", BOOL), matrix("p")],
    );
    let given = body(
        &read("c", "d"),
        vec![matrix("s")],
        vec![matrix("t"), matrix("p")],
    );
    let carried = node("Loop", &["M", "", "B", "C"], &["F", "G", "Y"], &[carrying]);
    add(
        "LoopUnaskedRead",
        over(&trips(4), &one, ["M", ""], &["F", "Y"], given)
            .counted()
            .by(&asked(true), vec![carried]),
    );
}

/// Loops that carry a value of another length in each run.
fn changing(add: &mut impl FnMut(&str, Spec)) {
    let grown = || {
        body(
            &[
                node("Concat", &["s", "A"], &["t"], &[("axis", i(0))]),
                node("ReduceSum", &["t"], &["p"], &[("keepdims", i(0))]),
                kept(),
            ],
            vec![open("s")],
            vec![open("t"), scalar("p", FLOAT)],
        )
    };
    let two = || [trips(2), asked(true)].concat();
    add(
        "LoopGrown",
        over(&[], &two(), ["M", "C"], &["Y", "P"], grown()).counted(),
    );
    add(
        "LoopGrownSums",
        over(&trips(3), &asked(true), ["M", "C"], &["F", "Y"], grown()).counted(),
    );
    let tensors = |name: &str| ValueInfoProto {
        name: Some(name.to_string()),
        r#type: Some(sequence_type(tensor_type(FLOAT, None))),
        ..ValueInfoProto::default()
    };
    let gathering = [body(
        &[
            node("LessOrEqual", &["K", "n"], &["k"], &[]),
            node("Compress", &["A", "k"], &["r"], &[("axis", i(0))]),
            node("SequenceInsert", &["s", "r"], &["t"], &[]),
            kept(),
        ],
        vec![tensors("s")],
        vec![tensors("t")],
    )];
    let gathered = |first: Node| {
        Spec::new(
            &[("A", float(&[4, 3])), ("M", int64(&[], &[3]))],
            vec![
                first,
                node("Loop", &["M", "", "E"], &["L"], &gathering),
                node("ConcatFromSequence", &["L"], &["Y"], &[("axis", i(0))]),
            ],
        )
        .opset(16)
        .inits(&[("K", int64(&[4], &[0, 1, 2, 3]))])
        .counted()
    };
    add(
        "LoopSequence",
        gathered(node("SequenceEmpty", &[], &["E"], &[])),
    );
    add(
        "LoopSequenceHeld",
        gathered(node("SequenceConstruct", &["A"], &["E"], &[])),
    );
    // A device computes over what the loop left, whose length is the run's.
    let mut after = over(
        &trips(2),
        &[&asked(true)[..], &[("W", floats(&[3], &[0.5, -2.0, 3.0]))]].concat(),
        ["M", "C"],
        &["F", "P"],
        grown(),
    )
    .counted();
    after.nodes.push(node("Mul", &["F", "W"], &["Y"], &[]));
    add("LoopThenDevice", after);
}
