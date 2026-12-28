//! The cases of the ensembles of trees of `ai.onnx.ml`.

use loam_oracle::model::{Attr, UINT8, f32_tensor, tensor_attr};

use super::classical::{
    classified, each_row, highest, listed, reals, showing, table, transformed, whole,
};
use super::definition::text;
use super::{Named, Spec, T, Values, floats, i, int64, ints, one, s};

type Attrs = Vec<(&'static str, Attr)>;

/// A tree of an ensemble.
#[derive(Clone)]
enum Tree {
    /// A target and a weight for each vote.
    Leaf(Vec<(i64, f64)>),
    Split(Box<Split>),
}

#[derive(Clone)]
struct Split {
    feature: i64,
    mode: &'static str,
    value: f64,
    /// Whether a NaN goes where the comparison holds.
    tracks: bool,
    yes: Tree,
    no: Tree,
}

fn leaf(target: i64, weight: f64) -> Tree {
    Tree::Leaf(vec![(target, weight)])
}

fn split(feature: i64, mode: &'static str, value: f64, yes: Tree, no: Tree) -> Tree {
    Tree::Split(Box::new(Split {
        feature,
        mode,
        value,
        tracks: false,
        yes,
        no,
    }))
}

/// `tree`, whose root sends a NaN where its comparison holds.
fn tracking(tree: Tree) -> Tree {
    match tree {
        Tree::Split(split) => Tree::Split(Box::new(Split {
            tracks: true,
            ..*split
        })),
        Tree::Leaf(_) => tree,
    }
}

/// The attributes that list trees a node at a time.
#[derive(Default)]
struct Nodes {
    trees: Vec<i64>,
    ids: Vec<i64>,
    features: Vec<i64>,
    modes: Vec<String>,
    values: Vec<f64>,
    tracks: Vec<i64>,
    yes: Vec<i64>,
    no: Vec<i64>,
    /// The tree, the node, the target and the weight of each.
    votes: Vec<(i64, i64, i64, f64)>,
}

impl Nodes {
    /// Adds the nodes of `tree`, which is number `at`, and gives its root's id.
    fn grow(&mut self, tree: &Tree, at: i64) -> i64 {
        let id = self.trees.iter().filter(|t| **t == at).count() as i64;
        let row = self.ids.len();
        self.trees.push(at);
        self.ids.push(id);
        self.features.push(0);
        self.modes.push("LEAF".to_string());
        self.values.push(0.0);
        self.tracks.push(0);
        self.yes.push(0);
        self.no.push(0);
        match tree {
            Tree::Leaf(votes) => {
                let own = votes
                    .iter()
                    .map(|(target, weight)| (at, id, *target, *weight));
                self.votes.extend(own);
            }
            Tree::Split(split) => {
                self.features[row] = split.feature;
                self.modes[row] = split.mode.to_string();
                self.values[row] = split.value;
                self.tracks[row] = i64::from(split.tracks);
                self.yes[row] = self.grow(&split.yes, at);
                self.no[row] = self.grow(&split.no, at);
            }
        }
        id
    }
}

/// The attributes of `trees`, whose votes are under `votes`.
fn listing(trees: &[Tree], votes: [&'static str; 4]) -> Attrs {
    let mut t = Nodes::default();
    for (at, tree) in trees.iter().enumerate() {
        t.grow(tree, at as i64);
    }
    let of = |part: fn(&(i64, i64, i64, f64)) -> i64| {
        ints(&t.votes.iter().map(part).collect::<Vec<_>>())
    };
    let weights: Vec<f64> = t.votes.iter().map(|v| v.3).collect();
    let mut attrs = vec![
        ("nodes_treeids", ints(&t.trees)),
        ("nodes_nodeids", ints(&t.ids)),
        ("nodes_featureids", ints(&t.features)),
        ("nodes_modes", Attr::Strs(t.modes.clone())),
        ("nodes_values", reals(&t.values)),
        ("nodes_truenodeids", ints(&t.yes)),
        ("nodes_falsenodeids", ints(&t.no)),
        (votes[0], of(|v| v.0)),
        (votes[1], of(|v| v.1)),
        (votes[2], of(|v| v.2)),
        (votes[3], reals(&weights)),
    ];
    if t.tracks.contains(&1) {
        attrs.push(("nodes_missing_value_tracks_true", ints(&t.tracks)));
    }
    attrs
}

const TARGET: [&str; 4] = [
    "target_treeids",
    "target_nodeids",
    "target_ids",
    "target_weights",
];
const CLASS: [&str; 4] = [
    "class_treeids",
    "class_nodeids",
    "class_ids",
    "class_weights",
];

fn ensemble(op: &str, version: i64, x: &T, attrs: &[(&'static str, Attr)]) -> Spec {
    let nodes = one(&format!("ai.onnx.ml.{op}"), &["A"], attrs);
    Spec::new(&[("A", x.clone())], nodes).learned(version)
}

/// The weights of the votes that the trees of `c` give each target for `row`.
fn voted(c: &Spec, names: [&str; 4], row: &[f64], targets: usize) -> Vec<Vec<f64>> {
    let [trees, ids] = ["nodes_treeids", "nodes_nodeids"].map(|name| whole(c, name));
    let [yes, no] = ["nodes_truenodeids", "nodes_falsenodeids"].map(|name| whole(c, name));
    let features = whole(c, "nodes_featureids");
    let tracks = whole(c, "nodes_missing_value_tracks_true");
    let values = listed(c, "nodes_values");
    let Some(Attr::Strs(modes)) = c.nodes[0].attr("nodes_modes") else {
        panic!("the trees state their modes")
    };
    let [voters, nodes, chosen] = [names[0], names[1], names[2]].map(|name| whole(c, name));
    let weights = listed(c, names[3]);
    let mut votes = vec![Vec::new(); targets];
    for tree in 0..=*trees.iter().max().expect("an ensemble holds a tree") {
        let place = |id: i64| (0..ids.len()).find(|n| trees[*n] == tree && ids[*n] == id);
        let mut at = place(0).expect("a tree has a root");
        while modes[at] != "LEAF" {
            let (x, limit) = (row[features[at] as usize], values[at]);
            let order = x.partial_cmp(&limit);
            // "For each node, define what to do in the presence of a missing
            // value", which holds of every mode.
            let holds = order.map_or(tracks.get(at) == Some(&1), |order| {
                match modes[at].as_str() {
                    "BRANCH_LEQ" => order.is_le(),
                    "BRANCH_LT" => order.is_lt(),
                    "BRANCH_GTE" => order.is_ge(),
                    "BRANCH_GT" => order.is_gt(),
                    "BRANCH_EQ" => order.is_eq(),
                    _ => order.is_ne(),
                }
            });
            at = place(if holds { yes[at] } else { no[at] }).expect("a branch leads to a node");
        }
        for v in 0..weights.len() {
            if voters[v] == tree && nodes[v] == ids[at] {
                votes[chosen[v] as usize].push(weights[v]);
            }
        }
    }
    votes
}

/// `TreeEnsembleRegressor`, whose base values are "added to final prediction
/// after applying `aggregate_function`", whose NaN goes by
/// `nodes_missing_value_tracks_true` alone, and which transforms any number of
/// targets. onnxruntime adds no base to a target without a vote, sends a NaN
/// where `BRANCH_NEQ` holds, and leaves out a transform but `PROBIT` of a single
/// target.
fn regressed_exact(c: &Spec, given: &Named) -> Values {
    let Some(Attr::Int(targets)) = c.nodes[0].attr("n_targets") else {
        panic!("the regressor states its targets")
    };
    let targets = *targets as usize;
    let trees = whole(c, "nodes_treeids")
        .iter()
        .max()
        .map_or(0, |last| last + 1);
    let how = text(&c.nodes[0], "aggregate_function", "SUM");
    let base = listed(c, "base_values");
    table(&each_row(&given[0].1, |row| {
        let votes = voted(c, TARGET, row, targets);
        let one = |(t, votes): (usize, &Vec<f64>)| {
            let sum: f64 = votes.iter().sum();
            let own = match how {
                "AVERAGE" => sum / trees as f64,
                "MIN" => votes.iter().copied().reduce(f64::min).unwrap_or(0.0),
                "MAX" => votes.iter().copied().reduce(f64::max).unwrap_or(0.0),
                _ => sum,
            };
            own + base.get(t).copied().unwrap_or(0.0)
        };
        let scores: Vec<f64> = votes.iter().enumerate().map(one).collect();
        transformed(c, &scores)
    }))
}

/// `TreeEnsembleClassifier` where votes are for more than one label or for the
/// only one: the score of a class is the sum of its votes, and the class with
/// the highest is on top. onnxruntime gives the labels 0 and 1 for two whatever
/// they are named, and takes the top one from those that have a vote.
fn classified_exact(c: &Spec, given: &Named) -> Values {
    let targets = whole(c, "classlabels_int64s").len();
    let base = listed(c, "base_values");
    let rows = each_row(&given[0].1, |row| {
        let votes = voted(c, CLASS, row, targets);
        let scores = votes.iter().enumerate();
        let scores: Vec<f64> = scores
            .map(|(t, own)| own.iter().sum::<f64>() + base.get(t).copied().unwrap_or(0.0))
            .collect();
        let best = highest(&scores);
        (scores, best)
    });
    classified(c, "classlabels_int64s", &rows)
}

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let x = floats(
        &[5, 2],
        &[-1.0, 0.0, 0.5, 2.0, 1.0, -1.0, 2.0, 0.5, 3.0, 1.0],
    );
    comparisons(add);
    regressors(add, &x);
    classifiers(add, &x);
    numbered(add);
}

fn regressor(x: &T, trees: &[Tree], targets: i64, more: &[(&'static str, Attr)]) -> Spec {
    let mut attrs = listing(trees, TARGET);
    attrs.push(("n_targets", i(targets)));
    attrs.extend_from_slice(more);
    ensemble("TreeEnsembleRegressor", 3, x, &attrs)
}

/// Each comparison of a value below, equal to and above the node's, and of a NaN.
fn comparisons(add: &mut impl FnMut(&str, Spec)) {
    let x = floats(&[4, 1], &[0.25, 0.5, 1.0, f64::NAN]);
    let test = |mode| split(0, mode, 0.5, leaf(0, 1.0), leaf(0, 2.0));
    for (name, mode) in [
        ("LEQ", "BRANCH_LEQ"),
        ("LT", "BRANCH_LT"),
        ("GTE", "BRANCH_GTE"),
        ("GT", "BRANCH_GT"),
        ("EQ", "BRANCH_EQ"),
    ] {
        let case = regressor(&x, &[test(mode)], 1, &[]);
        add(&format!("TreeEnsembleRegressor{name}"), case);
    }
    let case = regressor(&x, &[test("BRANCH_NEQ")], 1, &[]);
    add("TreeEnsembleRegressorNEQ", case.exact(regressed_exact));
    let both = [
        tracking(test("BRANCH_LEQ")),
        split(
            0,
            "BRANCH_GT",
            0.25,
            tracking(test("BRANCH_LT")),
            leaf(0, 8.0),
        ),
        tracking(split(
            0,
            "BRANCH_GTE",
            1.0,
            leaf(0, 16.0),
            test("BRANCH_EQ"),
        )),
    ];
    let case = regressor(&x, &both, 1, &[]).exact(regressed_exact);
    add("TreeEnsembleRegressorTracks", case);
}

fn regressors(add: &mut impl FnMut(&str, Spec), x: &T) {
    let deep = split(1, "BRANCH_LEQ", 0.5, leaf(0, 0.25), leaf(0, 0.5));
    let single = [
        split(0, "BRANCH_LEQ", 0.5, leaf(0, 1.0), deep),
        leaf(0, 0.125),
    ];
    let base = |values: &[f64]| ("base_values", reals(values));
    let case = regressor(x, &single, 1, &[base(&[10.0])]);
    add("TreeEnsembleRegressor", case);
    let two = [
        split(0, "BRANCH_LEQ", 0.5, leaf(0, 1.0), leaf(1, 3.0)),
        split(
            1,
            "BRANCH_LEQ",
            0.5,
            leaf(0, -2.0),
            Tree::Leaf(vec![(0, 0.5), (1, 5.0)]),
        ),
    ];
    for function in ["AVERAGE", "SUM", "MIN", "MAX"] {
        let how = [("aggregate_function", s(function))];
        let case = regressor(x, &two, 2, &how);
        add(&format!("TreeEnsembleRegressor{function}"), case);
    }
    let how = [("aggregate_function", s("MIN")), base(&[10.0, 20.0])];
    let case = regressor(x, &two, 2, &how).exact(regressed_exact);
    add("TreeEnsembleRegressorBase", case);
    let unit = [
        split(0, "BRANCH_LEQ", 0.5, leaf(0, 0.25), leaf(1, 0.5)),
        split(1, "BRANCH_LEQ", 0.5, leaf(1, 0.125), leaf(0, 0.375)),
    ];
    for transform in ["LOGISTIC", "SOFTMAX", "SOFTMAX_ZERO"] {
        let case = regressor(x, &unit, 2, &[("post_transform", s(transform))]);
        add(&format!("TreeEnsembleRegressor{transform}"), case);
    }
    let how = [("post_transform", s("LOGISTIC"))];
    let case = regressor(x, &single, 1, &how).exact(regressed_exact);
    add("TreeEnsembleRegressorSingleLOGISTIC", case);
}

fn classifier(x: &T, trees: &[Tree], labels: &[i64], more: &Attrs, shown: &str) -> Spec {
    let mut attrs = listing(trees, CLASS);
    attrs.push(("classlabels_int64s", ints(labels)));
    attrs.extend_from_slice(more);
    showing(ensemble("TreeEnsembleClassifier", 3, x, &attrs), shown)
}

fn classifiers(add: &mut impl FnMut(&str, Spec), x: &T) {
    let through = |transform| vec![("post_transform", s(transform))];
    // Three weights for class `at`, the first of a row that goes to `yes`.
    let shared = |at, weights: [f64; 3]| {
        let deep = split(
            1,
            "BRANCH_LEQ",
            0.5,
            leaf(at, weights[1]),
            leaf(at, weights[2]),
        );
        split(0, "BRANCH_LEQ", 0.5, leaf(at, weights[0]), deep)
    };
    let [positive, signed] = [[0.25, 0.75, 0.5], [-0.25, 0.75, 0.125]];
    for (name, at, weights) in [
        ("First", 0, positive),
        ("Second", 1, positive),
        ("SignedFirst", 0, signed),
        ("SignedSecond", 1, signed),
        ("WithZero", 0, [0.0, 0.25, 0.75]),
    ] {
        let tree = [shared(at, weights)];
        for (output, shown) in [("Label", "Y"), ("Scores", "Z")] {
            let case = classifier(x, &tree, &[4, 6], &Attrs::new(), shown);
            add(&format!("TreeEnsembleClassifier{name}{output}"), case);
        }
    }
    let first = [shared(0, positive)];
    for transform in ["LOGISTIC", "SOFTMAX", "SOFTMAX_ZERO"] {
        let case = classifier(x, &first, &[4, 6], &through(transform), "Z");
        add(&format!("TreeEnsembleClassifierFirst{transform}"), case);
    }
    let second = [shared(1, positive)];
    let case = classifier(x, &second, &[4, 6], &through("LOGISTIC"), "Z");
    add("TreeEnsembleClassifierSecondLOGISTIC", case);
    let based = vec![("base_values", reals(&[0.25]))];
    for (output, shown) in [("Label", "Y"), ("Scores", "Z")] {
        let case = classifier(x, &first, &[4, 6], &based, shown);
        add(&format!("TreeEnsembleClassifierBased{output}"), case);
    }

    let halves = |a: f64, b: f64| Tree::Leaf(vec![(0, a), (1, b)]);
    let both = [split(
        0,
        "BRANCH_LEQ",
        0.5,
        halves(0.75, 0.25),
        halves(0.25, 0.75),
    )];
    let mut three = shared(2, positive);
    if let Tree::Split(split) = &mut three {
        split.yes = leaf(0, 0.375);
    }
    let three = [
        three,
        split(1, "BRANCH_LEQ", 0.5, leaf(1, 0.5), leaf(2, 0.125)),
    ];
    for (output, shown) in [("Label", "Y"), ("Scores", "Z")] {
        let case = classifier(x, &both, &[4, 6], &Attrs::new(), shown);
        let name = format!("TreeEnsembleClassifierBoth{output}");
        add(&name, case.exact(classified_exact));
        let case = classifier(x, &three, &[4, 6, 8], &Attrs::new(), shown);
        add(&format!("TreeEnsembleClassifierThree{output}"), case);
        let case = classifier(x, &first, &[4], &Attrs::new(), shown);
        let name = format!("TreeEnsembleClassifierLone{output}");
        add(&name, case.exact(classified_exact));
    }
    let case = classifier(x, &three, &[4, 6, 8], &through("SOFTMAX"), "Z");
    add("TreeEnsembleClassifierThreeSOFTMAX", case);
    let whole = int64(&[3, 2], &[0, 1, 1, 0, 2, 3]);
    let case = classifier(&whole, &three, &[4, 6, 8], &Attrs::new(), "Z");
    add("TreeEnsembleClassifierInt64", case);
    // Every vote is negative, so a class without one is on top.
    let losing = [shared(1, [-0.25, -0.75, -0.5])];
    let case = classifier(x, &losing, &[4, 6, 8], &Attrs::new(), "Y");
    add(
        "TreeEnsembleClassifierUnvotedLabel",
        case.exact(classified_exact),
    );
}

/// `TreeEnsemble`, which numbers its nodes, its leaves and its enumerations.
fn numbered(add: &mut impl FnMut(&str, Spec)) {
    let reals = |name: &'static str, values: &[f32]| {
        (name, f32_tensor(name, &[values.len() as i64], values))
    };
    let modes = |modes: &[u8]| {
        let given = tensor_attr("nodes_modes", UINT8, &[modes.len() as i64], modes.to_vec());
        ("nodes_modes", given)
    };
    // The example of `test_ai_onnx_ml_tree_ensemble_set_membership`.
    let members = [1.2, 3.7, 8.0, 9.0, f32::NAN, 12.0, 7.0, f32::NAN];
    let mut sets = vec![
        ("n_targets", i(4)),
        reals("membership_values", &members),
        ("tree_roots", ints(&[0])),
        modes(&[0, 6, 6]),
        ("nodes_featureids", ints(&[0, 0, 0])),
        reals("nodes_splits", &[11.0, 232_344.0, f32::NAN]),
        ("nodes_trueleafs", ints(&[0, 1, 1])),
        ("nodes_truenodeids", ints(&[1, 0, 1])),
        ("nodes_falseleafs", ints(&[1, 0, 1])),
        ("nodes_falsenodeids", ints(&[2, 2, 3])),
        ("leaf_targetids", ints(&[0, 1, 2, 3])),
        reals("leaf_weights", &[1.0, 10.0, 1000.0, 100.0]),
    ];
    let x = floats(&[6, 1], &[1.2, 3.4, -0.12, f64::NAN, 12.0, 7.0]);
    add(
        "TreeEnsembleMembers",
        ensemble("TreeEnsemble", 5, &x, &sets),
    );
    sets.push(("nodes_missing_value_tracks_true", ints(&[1, 0, 1])));
    add("TreeEnsembleTracks", ensemble("TreeEnsemble", 5, &x, &sets));

    // Of two trees, the second is a leaf: "having a single `nodes_*` entry with
    // true and false branches referencing the same `leaf_*` entry".
    let trees = [
        ("n_targets", i(2)),
        ("tree_roots", ints(&[0, 3])),
        modes(&[0, 3, 2, 0]),
        ("nodes_featureids", ints(&[0, 1, 0, 0])),
        reals("nodes_splits", &[3.0, 1.5, 4.0, 0.0]),
        ("nodes_trueleafs", ints(&[0, 1, 1, 1])),
        ("nodes_truenodeids", ints(&[1, 0, 1, 4])),
        ("nodes_falseleafs", ints(&[0, 1, 1, 1])),
        ("nodes_falsenodeids", ints(&[2, 2, 3, 4])),
        ("leaf_targetids", ints(&[0, 1, 0, 1, 0])),
        reals("leaf_weights", &[0.5, 0.25, -0.75, 1.5, 0.125]),
    ];
    let x = floats(&[4, 2], &[1.0, 3.0, 2.0, 1.5, 4.0, 1.0, 3.5, 2.0]);
    // "One of 'NONE' (0), 'SOFTMAX' (1), 'LOGISTIC' (2), 'SOFTMAX_ZERO' (3)", of
    // which onnxruntime takes 1 for `LOGISTIC` and 2 for `SOFTMAX`.
    for (name, function, transform, taken) in [
        ("TreeEnsembleAVERAGE", 0, 0, 0),
        ("TreeEnsembleSOFTMAX", 1, 1, 2),
        ("TreeEnsembleMINLOGISTIC", 2, 2, 1),
        ("TreeEnsembleMAXSOFTMAX_ZERO", 3, 3, 3),
    ] {
        let through = |transform| {
            let mut attrs = trees.to_vec();
            attrs.push(("aggregate_function", i(function)));
            attrs.push(("post_transform", i(transform)));
            ensemble("TreeEnsemble", 5, &x, &attrs)
        };
        add(name, through(transform).by(&[], through(taken).nodes));
    }
}
