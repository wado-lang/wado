//! The cases of the operators that generate tokens by a decoder of their own.

use loam_oracle::model::{Attr, Dim, FLOAT, INT32, INT64, node, value_info};

use super::recurrence::region;
use super::{Spec, T, encoded_searches, f, floats, i, int64, integers, ints, named, to};

/// How many tokens the decoder scores.
pub(super) const VOCABULARY: i64 = 6;

/// The token that ends a sequence, and the one that fills what is left of it.
const END: i64 = 5;
const PAD: i64 = 0;

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    greedy_searches(add);
    samplings(add);
    beam_searches(add);
    encoded_searches::cases(add);
}

/// A decoder as onnxruntime reads GPT-2's, of one layer of one head whose key
/// and value are the token. Its scores are the row `Table` holds of the token,
/// moved by `shifted`, `Add` or `Sub`, by the mean of the tokens so far, by the
/// token's position and by how many tokens the mask admits. onnxruntime feeds
/// every body of a search the values one of them reads, so all read the same.
fn decoder(name: &str, shifted: &str) -> Attr {
    let nodes = [
        node("Gather", &["Table", "input_ids"], &["row"], &[]),
        node("Cast", &["input_ids"], &["held"], &[to(FLOAT)]),
        node("Unsqueeze", &["held", "Around"], &["key"], &[]),
        node("Concat", &["key", "key"], &["pair"], &[("axis", i(0))]),
        node(
            "Concat",
            &["past_0", "pair"],
            &["present_0"],
            &[("axis", i(3))],
        ),
        node(
            "ReduceMean",
            &["present_0"],
            &["mean"],
            &[("axes", ints(&[0, 2, 4])), ("keepdims", i(0))],
        ),
        node("ReduceMean", &["mean"], &["level"], &[("axes", ints(&[1]))]),
        node("Cast", &["position_ids"], &["at"], &[to(FLOAT)]),
        node("Cast", &["attention_mask"], &["seen"], &[to(FLOAT)]),
        node("ReduceSum", &["seen", "One"], &["count"], &[]),
        node("Add", &["at", "count"], &["reach"], &[]),
        node("Add", &["reach", "level"], &["moved"], &[]),
        node("Unsqueeze", &["moved", "Last"], &["moves"], &[]),
        node("Mul", &["moves", "Slope"], &["shift"], &[]),
        node(shifted, &["row", "shift"], &["logits"], &[]),
    ];
    let tensor = |name, element, dims: &[Dim]| value_info(name, element, Some(dims));
    let [batch, sequence, total] = ["batch", "sequence", "total"].map(Dim::Param);
    let ids = |name| tensor(name, INT32, &[batch.clone(), sequence.clone()]);
    let cache = |name, length| {
        let [pair, one] = [2, 1].map(Dim::Value);
        tensor(
            name,
            FLOAT,
            &[pair, batch.clone(), one.clone(), length, one],
        )
    };
    region(
        name,
        &nodes,
        vec![
            ids("input_ids"),
            ids("position_ids"),
            tensor("attention_mask", INT32, &[batch.clone(), total.clone()]),
            cache("past_0", Dim::Param("past")),
        ],
        vec![
            tensor(
                "logits",
                FLOAT,
                &[batch.clone(), sequence.clone(), Dim::Value(VOCABULARY)],
            ),
            cache("present_0", total.clone()),
        ],
    )
}

/// The scores of each token after each, drawn by `seed`, the padding's below
/// all others.
fn drawn(seed: i64) -> T {
    let mut state = seed * 7919 + 13;
    let scores: Vec<f64> = (0..VOCABULARY * VOCABULARY)
        .map(|at| {
            state = state * 48271 % 2_147_483_647;
            let drawn = (state % 1000) as f64 / 250.0;
            if at % VOCABULARY == PAD {
                drawn - 9.0
            } else {
                drawn
            }
        })
        .collect();
    floats(&[VOCABULARY, VOCABULARY], &scores)
}

/// `values`, int32 as the operators take their operands.
pub(super) fn whole(dims: &[i64], values: &[i64]) -> T {
    integers(INT32, dims, values)
}

/// A search `op` for two prompts, over the tables `seed` draws, from the
/// operands `rest` after the prompt, held as `held`. Its output `at` is `out`.
pub(super) struct Asked<'a> {
    pub(super) op: &'a str,
    pub(super) seed: i64,
    pub(super) prompt: [i64; 6],
    pub(super) rest: &'a str,
    pub(super) held: &'a [(&'static str, T)],
    pub(super) attrs: &'a [(&'static str, Attr)],
    pub(super) at: usize,
}

impl Asked<'_> {
    pub(super) fn spec(&self) -> Spec {
        let mut attrs = Vec::new();
        if !self.attrs.iter().any(|(name, _)| *name == "decoder") {
            attrs.push(("decoder", decoder("decoder", "Add")));
        }
        attrs.extend([("eos_token_id", i(END)), ("pad_token_id", i(PAD))]);
        attrs.extend(self.attrs.iter().cloned());
        let operands: Vec<&str> = std::iter::once("ids")
            .chain(self.rest.split(' ').map(|x| if x == "_" { "" } else { x }))
            .collect();
        let given = ["S", "P", "E"];
        let mut nodes = vec![
            node("Cast", &["A"], &["ids"], &[to(INT32)]),
            node(self.op, &operands, &given[..=self.at], &attrs),
        ];
        let mut unfilled = Vec::new();
        match self.at {
            0 => nodes.push(node("Cast", &["S"], &["Y"], &[to(INT64)])),
            2 => {
                // -1e9 fills the scores no beam gives. Beside it every other
                // score is within the conformance tests' tolerance of 0.
                nodes.extend([
                    node("Equal", &["E", "Fill"], &["filled"], &[]),
                    node("Where", &["filled", "Under", "E"], &["Y"], &[]),
                ]);
                unfilled = vec![
                    ("Fill", floats(&[], &[-1e9])),
                    ("Under", floats(&[], &[-10.0])),
                ];
            }
            at => nodes.push(node("Identity", &[given[at]], &["Y"], &[])),
        }
        let own = [
            ("Table", drawn(self.seed)),
            ("Slope", floats(&[6], &[0.0, 0.1, -0.1, 0.05, 0.12, -0.02])),
            ("Around", int64(&[3], &[0, 2, 4])),
            ("One", int64(&[1], &[1])),
            ("Last", int64(&[1], &[2])),
        ];
        Spec::new(&[("A", int64(&[2, 3], &self.prompt))], nodes)
            .microsoft()
            .inits(&[&own, self.held, &unfilled].concat())
            .out(if self.at == 0 { INT64 } else { FLOAT })
            .counted()
    }
}

/// Two prompts, the second of which starts by padding.
pub(super) const PROMPTS: [i64; 6] = [1, 2, 4, PAD, 3, 1];

/// `spec` whose counts `most`, `beams` and `returned` the run is given, each as
/// an input of its own.
fn fed(mut spec: Spec) -> Spec {
    for (count, input) in [("most", "B"), ("beams", "C"), ("returned", "D")] {
        let Some(at) = spec.inits.iter().position(|(name, _)| name == count) else {
            continue;
        };
        let (_, held) = spec.inits.remove(at);
        spec.nodes
            .insert(1, node("Cast", &[input], &[count], &[to(INT32)]));
        spec.inputs
            .extend(named(&[(input, int64(&[1], held.fed().ints()))]));
    }
    spec
}

/// `spec`, a greedy search, compared up to the end of each row and as padding
/// after it: once every row has ended, onnxruntime leaves what is left of its
/// output unwritten.
fn padded(spec: Spec) -> Spec {
    // All but the cast that reads the search.
    let mut nodes = spec.nodes[..spec.nodes.len() - 1].to_vec();
    nodes.extend([
        node("Cast", &["S"], &["wide"], &[to(INT64)]),
        node(
            "Split",
            &["wide", "Parts"],
            &["head", "tail"],
            &[("axis", i(1))],
        ),
        node("Equal", &["tail", "Pad"], &["ends"], &[]),
        node("Cast", &["ends"], &["marks"], &[to(INT64)]),
        node("CumSum", &["marks", "Along"], &["count"], &[]),
        node("Greater", &["count", "Pad"], &["over"], &[]),
        node("Where", &["over", "Pad", "tail"], &["kept"], &[]),
        node("Concat", &["head", "kept"], &["Y"], &[("axis", i(1))]),
    ]);
    let inits = [
        ("Parts", int64(&[2], &[3, 6])),
        ("Pad", int64(&[], &[PAD])),
        ("Along", int64(&[], &[1])),
    ];
    spec.by(&inits, nodes)
}

/// `Sampling` whose `top_p` leaves one token to draw, so that each is settled.
fn samplings(add: &mut impl FnMut(&str, Spec)) {
    let most = ("most", whole(&[1], &[9]));
    let mut one_left =
        |name: &str, rest: &str, more: &[(&'static str, T)], attrs: &[(&'static str, Attr)]| {
            let spec = Asked {
                op: "com.microsoft.Sampling",
                seed: 2,
                prompt: PROMPTS,
                rest,
                held: &[std::slice::from_ref(&most), more].concat(),
                attrs: &[&[("top_p", f(0.01))], attrs].concat(),
                at: 0,
            };
            add(name, padded(spec.spec()));
        };
    one_left("Sampling", "most", &[], &[]);
    one_left(
        "SamplingCustom",
        "most",
        &[],
        &[
            ("custom", i(1)),
            ("min_tokens_to_keep", i(3)),
            ("temperature", f(0.5)),
        ],
    );
    one_left(
        "SamplingWeighed",
        "most least penalty barred _ mask _ own",
        &[
            ("least", whole(&[1], &[7])),
            ("penalty", floats(&[1], &[1.7])),
            ("barred", whole(&[6], &[1, 1, 0, 1, 1, 1])),
            ("mask", whole(&[2, 3], &[0, 1, 1, 1, 0, 1])),
            ("own", whole(&[1], &[3])),
        ],
        &[
            ("min_tokens_to_keep", i(1)),
            ("model_type", i(0)),
            ("no_repeat_ngram_size", i(2)),
            ("vocab_size", i(6)),
        ],
    );
}

fn greedy_searches(add: &mut impl FnMut(&str, Spec)) {
    let most = ("most", whole(&[1], &[9]));
    let search = |seed, rest: &str, more: &[(&'static str, T)], attrs: &[(&'static str, Attr)]| {
        let held = [std::slice::from_ref(&most), more].concat();
        let op = "com.microsoft.GreedySearch";
        Asked {
            op,
            seed,
            prompt: PROMPTS,
            rest,
            held: &held,
            attrs,
            at: 0,
        }
        .spec()
    };
    let asked = |seed, rest: &str, more: &[(&'static str, T)], attrs: &[(&'static str, Attr)]| {
        padded(search(seed, rest, more, attrs))
    };
    let one = |value| floats(&[1], &[value]);
    add("GreedySearchDefaults", asked(1, "most", &[], &[]));
    add("GreedySearchFed", padded(fed(search(2, "most", &[], &[]))));
    add(
        "GreedySearch",
        asked(
            2,
            "most",
            &[],
            &[("model_type", i(0)), ("vocab_size", i(6))],
        ),
    );
    add(
        "GreedySearchLeast",
        // Which, without a least length, ends both rows ahead of it.
        asked(
            1,
            "most least",
            &[("least", whole(&[1], &[7]))],
            &[("no_repeat_ngram_size", i(2))],
        ),
    );
    add(
        "GreedySearchPenalty",
        asked(4, "most _ penalty", &[("penalty", one(1.7))], &[]),
    );
    for size in 1..=3 {
        add(
            &format!("GreedySearchNoRepeat{size}"),
            asked(1, "most", &[], &[("no_repeat_ngram_size", i(size))]),
        );
    }
    let barred = [("barred", whole(&[6], &[1, 1, 0, 1, 0, 1]))];
    add(
        "GreedySearchVocabulary",
        asked(2, "most _ _ barred", &barred, &[]),
    );
    let first = [(
        "first",
        whole(&[2, 6], &[1, 1, 0, 1, 0, 1, 0, 0, 1, 0, 0, 0]),
    )];
    add(
        "GreedySearchPrefix",
        asked(2, "most _ _ _ first", &first, &[]),
    );
    let mask = [("mask", whole(&[2, 3], &[0, 1, 1, 1, 0, 1]))];
    add(
        "GreedySearchMask",
        asked(2, "most _ _ _ _ mask", &mask, &[]),
    );
    add("GreedySearchInit", {
        let init = ("init_decoder", decoder("init", "Sub"));
        asked(2, "most", &[], &[init])
    });
}

fn beam_searches(add: &mut impl FnMut(&str, Spec)) {
    let asked =
        |seed, [beams, returned]: [i64; 2], penalty: f64, attrs: &[(&'static str, Attr)], at| {
            let held = [
                ("most", whole(&[1], &[9])),
                ("least", whole(&[1], &[0])),
                ("beams", whole(&[1], &[beams])),
                ("returned", whole(&[1], &[returned])),
                ("penalty", floats(&[1], &[penalty])),
            ];
            let rest = "most least beams returned penalty";
            let op = "com.microsoft.BeamSearch";
            Asked {
                op,
                seed,
                prompt: PROMPTS,
                rest,
                held: &held,
                attrs,
                at,
            }
            .spec()
        };
    let early = [("early_stopping", i(1))];
    add("BeamSearchDefaults", asked(1, [3, 3], 1.0, &[], 0));
    add("BeamSearchFed", fed(asked(3, [3, 2], 1.0, &[], 0)));
    add("BeamSearchFedScores", fed(asked(3, [3, 2], 1.0, &[], 1)));
    add(
        "BeamSearch",
        asked(
            3,
            [3, 2],
            1.0,
            &[("model_type", i(0)), ("early_stopping", i(0))],
            0,
        ),
    );
    add("BeamSearchScores", asked(3, [3, 2], 1.0, &[], 1));
    add("BeamSearchEveryScore", asked(3, [3, 2], 1.0, &[], 2));
    add(
        "BeamSearchEveryScoreEarly",
        asked(3, [3, 3], 2.0, &early, 2),
    );
    add("BeamSearchEveryScoreShort", asked(4, [2, 2], 0.3, &[], 2));
    add("BeamSearchEveryScoreStopped", {
        // The first prompt is over after four steps, the second before it. Of
        // what follows a prompt's end the documentation does not say.
        let mut stopped = asked(6, [2, 1], 0.3, &early, 2);
        let every = stopped.nodes.last_mut().expect("the search writes Y");
        every.outputs = vec!["Every".to_string()];
        stopped
            .nodes
            .push(node("Slice", &["Every", "From", "To"], &["Y"], &[]));
        let bounds = [("From", int64(&[2], &[0, 0])), ("To", int64(&[2], &[4, 1]))];
        stopped.inits.extend(named(&bounds));
        stopped
    });
    add("BeamSearchLong", asked(3, [3, 3], 2.0, &[], 0));
    add("BeamSearchLongScores", asked(3, [3, 3], 2.0, &[], 1));
    add("BeamSearchShort", asked(4, [2, 2], 0.3, &[], 0));
    add("BeamSearchEarly", asked(3, [3, 3], 2.0, &early, 0));
    add("BeamSearchEarlyScores", asked(3, [3, 3], 2.0, &early, 1));
    add("BeamSearchOne", asked(6, [1, 1], 1.0, &[], 1));
    add(
        "BeamSearchNoRepeat",
        asked(1, [2, 2], 1.0, &[("no_repeat_ngram_size", i(2))], 0),
    );
    let extended = |rest: &str, more: (&'static str, T), at| {
        let mut spec = asked(3, [3, 3], 1.0, &[], at);
        let inputs = &mut spec.nodes[1].inputs;
        inputs.extend(rest.split(' ').map(|x| {
            if x == "_" {
                String::new()
            } else {
                x.to_string()
            }
        }));
        spec.inits.extend(named(&[more]));
        spec
    };
    let penalty = ("repetition", floats(&[1], &[1.7]));
    add(
        "BeamSearchPenalty",
        extended("repetition", penalty.clone(), 0),
    );
    add(
        "BeamSearchPenaltyScores",
        extended("repetition", penalty, 1),
    );
    let barred = ("barred", whole(&[6], &[1, 1, 0, 1, 1, 1]));
    add("BeamSearchVocabulary", extended("_ barred", barred, 0));
    let first = (
        "first",
        whole(&[2, 6], &[1, 1, 1, 1, 0, 1, 0, 1, 1, 1, 1, 0]),
    );
    add("BeamSearchPrefix", extended("_ _ first", first, 0));
    let mask = ("mask", whole(&[2, 3], &[0, 1, 1, 1, 0, 1]));
    add("BeamSearchMask", extended("_ _ _ mask", mask, 1));
    let plain = ("processor", whole(&[1], &[0]));
    add(
        "BeamSearchUnprocessed",
        extended("_ _ _ _ _ processor", plain, 0),
    );
}
