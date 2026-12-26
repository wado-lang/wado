//! The cases of linear attention, ONNX's and onnxruntime's. onnxruntime's CPU
//! runs its own `LinearAttention`, without a window of states. It computes
//! `GatedDeltaNet` and what follows from it on other devices alone, so a
//! definition written from its documentation judges those.

use loam_oracle::model::{Attr, BFLOAT16, FLOAT, FLOAT16, INT32, Node, node};

use super::{
    Elements, Named, Oracle, Reals, Spec, T, Values, count, f, floats, halves, held_in, i, int64,
    integers, named, narrowed, operand, s,
};
use half::f16;

/// Operands by name, in no order.
type Given = Vec<(&'static str, T)>;

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    attention(add);
    trajectories(add);
    nets(add);
    mixers(add);
    replays(add);
}

/// The batch, the tokens, and the elements of a key's head and of a value's.
const SIZES: [i64; 4] = [2, 3, 2, 3];

const RULES: [(&str, &str); 4] = [
    ("Linear", "linear"),
    ("Gated", "gated"),
    ("Delta", "delta"),
    ("GatedDelta", "gated_delta"),
];

/// The operands of a `LinearAttention` of the query, key and state `heads`,
/// those the `given` letters name: the past `P`, the decay `D` of each head, or
/// `E` of each of its key's elements, and the rate `R` of each, or `S` of all.
fn operands(heads: [i64; 3], given: &str) -> Given {
    let [batch, tokens, width, depth] = SIZES;
    let [queries, keys, states] = heads;
    let all = [
        ("Q", vec![batch, tokens, queries * width]),
        ("K", vec![batch, tokens, keys * width]),
        ("V", vec![batch, tokens, states * depth]),
        ("P", vec![batch, states, width, depth]),
        ("D", vec![batch, tokens, states]),
        ("E", vec![batch, tokens, states * width]),
        ("R", vec![batch, tokens, states]),
        ("S", vec![batch, tokens, 1]),
    ];
    all.into_iter()
        .enumerate()
        .filter(|(_, (name, _))| "QKV".contains(name) || given.contains(name))
        .map(|(from, (name, dims))| (name, apart(&dims, from)))
        .collect()
}

/// Floats of at most a half, from the `from`th on, so that no two operands of a
/// case hold the same.
fn apart(dims: &[i64], from: usize) -> T {
    let all = halves(from + count(dims));
    let values: Vec<f64> = all[from..].iter().map(|v| v / 6.0).collect();
    floats(dims, &values)
}

/// `given`, with `more` in the place of what it holds of the same names.
fn with(mut given: Given, more: &[(&'static str, T)]) -> Given {
    given.retain(|(n, _)| !more.iter().any(|(m, _)| m == n));
    given.extend_from_slice(more);
    given
}

/// `op` over `inputs`, called by their names in the order of `operands`.
fn attending(
    op: &str,
    heads: [i64; 3],
    inputs: &[(&'static str, T)],
    outputs: &[&str],
    attrs: &[(&'static str, Attr)],
) -> Node {
    let one_of = |slot: &[&'static str]| {
        let held = inputs.iter().find(|(n, _)| slot.contains(n));
        held.map_or("", |(n, _)| *n)
    };
    let names = [
        "Q",
        "K",
        "V",
        one_of(&["P"]),
        one_of(&["D", "E"]),
        one_of(&["R", "S"]),
    ];
    let counts = [("q_num_heads", i(heads[0])), ("kv_num_heads", i(heads[1]))];
    node(op, &names, outputs, &[&counts[..], attrs].concat())
}

const CONTRIB: &str = "com.microsoft.LinearAttention";

/// `op` of `heads` over `given`, which onnxruntime's own computes.
fn attended(
    op: &str,
    heads: [i64; 3],
    given: &str,
    outputs: &[&str],
    attrs: &[(&'static str, Attr)],
) -> Spec {
    let inputs = operands(heads, given);
    let case = Spec::new(&inputs, vec![attending(op, heads, &inputs, outputs, attrs)]);
    if op == CONTRIB {
        return case.microsoft();
    }
    let mut case = case.opset(29).by(
        &[],
        vec![attending(CONTRIB, heads, &inputs, outputs, attrs)],
    );
    judged_by_contrib(&mut case);
    case
}

/// The graph onnxruntime runs in the place of `case` at an opset it knows, with
/// its own operators.
fn judged_by_contrib(case: &mut Spec) {
    case.domains = vec![("com.microsoft", 1)];
    if let Some(oracle) = &mut case.oracle {
        oracle.opset = Some(21);
    }
}

fn attention(add: &mut impl FnMut(&str, Spec)) {
    let ways = [
        ("LinearAttention", "LinearAttention"),
        ("ContribLinearAttention", CONTRIB),
    ];
    for (name, op) in ways {
        for (rule, spelled) in RULES {
            let given = match rule {
                "Linear" => "P",
                "Gated" => "D",
                "Delta" => "R",
                _ => "PDR",
            };
            let attrs = [("update_rule", s(spelled))];
            add(
                &format!("{name}{rule}"),
                attended(op, [2, 2, 2], given, &["Y", "F"], &attrs),
            );
        }
        add(
            &format!("{name}State"),
            attended(op, [2, 2, 2], "PES", &["O", "Y"], &[]),
        );
        add(
            &format!("{name}GroupedScaled"),
            attended(op, [4, 2, 2], "PER", &["Y", "F"], &[("scale", f(0.25))]),
        );
        let halves = |element: i32| {
            let case = attended(op, [2, 2, 2], "PDR", &["Y", "F"], &[]);
            let inputs = operands([2, 2, 2], "PDR");
            // "A float32 past_state therefore retains float32 state".
            let mut run = attending(CONTRIB, [2, 2, 2], &inputs, &["Z", "F"], &[]);
            for name in run.inputs.iter_mut().filter(|n| !n.is_empty()) {
                *name = format!("W{name}");
            }
            let element = move |name: &str| if name == "P" { FLOAT } else { element };
            let kind = element("Q");
            let mut held = held_in(
                case,
                element,
                &[],
                &[
                    run,
                    node("Cast", &["Z"], &["ZH"], &[super::to(kind)]),
                    node("Cast", &["ZH"], &["Y"], &[super::to(FLOAT)]),
                ],
            );
            judged_by_contrib(&mut held);
            held
        };
        add(&format!("{name}Half"), halves(FLOAT16));
        add(&format!("{name}BFloat16"), halves(BFLOAT16));
    }
    // "inverse GQA, where H_kv exceeds H_q, emits one per KV head".
    add(
        "ContribLinearAttentionInverseGrouped",
        attended(CONTRIB, [2, 4, 4], "PDR", &["Y", "F"], &[]),
    );
    // "Value/state head h uses query and key head floor(h/(H_v/H_kv))."
    for (name, outputs) in [("", ["Y", "F"]), ("State", ["O", "Y"])] {
        let heads = [2, 2, 4];
        let mut inputs = operands(heads, "PDR");
        let [mut fed, mut inits] = [Vec::new(), Vec::new()];
        let mut again = Vec::new();
        for (n, t) in inputs.drain(..) {
            if n == "Q" || n == "K" {
                again.push((n, repeated(&t, 2, 2)));
                inits.push((n, t));
            } else {
                fed.push((n, t));
            }
        }
        let all = [&inits[..], &fed[..]].concat();
        let apart = [("v_num_heads", i(4))];
        let mut case = Spec::new(
            &fed,
            vec![attending("LinearAttention", heads, &all, &outputs, &apart)],
        )
        .inits(&inits)
        .opset(29);
        case.oracle = Some(Oracle {
            inits: Some(named(&again)),
            nodes: Some(vec![attending(CONTRIB, [4, 4, 4], &all, &outputs, &[])]),
            ..Oracle::default()
        });
        judged_by_contrib(&mut case);
        add(&format!("LinearAttentionValueHeads{name}"), case);
    }
}

/// `t`, whose last axis holds `heads`, with each of them `times` over.
fn repeated(t: &T, heads: i64, times: i64) -> T {
    let values = t.values.as_ref().expect("the operand is valued").floats();
    let last = t.dims[t.dims.len() - 1];
    let each = (last / heads) as usize;
    let mut dims = t.dims.clone();
    *dims.last_mut().expect("an operand has axes") = last * times;
    let elements: Vec<f64> = values
        .chunks(each)
        .flat_map(|head| head.repeat(times as usize))
        .collect();
    floats(&dims, &elements)
}

/// The graph `case` is judged by, which joins the `parts` that `nodes` write
/// along `axis`.
fn judged(
    mut case: Spec,
    (inits, mut nodes): (Named, Vec<Node>),
    parts: &[String],
    axis: i64,
) -> Spec {
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    nodes.push(node("Concat", &parts, &["Y"], &[("axis", i(axis))]));
    case.oracle = Some(Oracle {
        inits: Some(inits),
        nodes: Some(nodes),
        ..Oracle::default()
    });
    judged_by_contrib(&mut case);
    case
}

/// `S0` to `S2`, the states after each token of `inputs`, from the ones `past`
/// names, with an axis for the token at `axis`.
fn after_each(inputs: &[(&'static str, T)], past: &str, axis: i64) -> (Named, Vec<Node>) {
    let mut inits = named(&[
        ("ZERO", int64(&[1], &[0])),
        ("ONE", int64(&[1], &[1])),
        ("AT", int64(&[1], &[axis])),
    ]);
    let mut nodes = Vec::new();
    for t in 0..SIZES[1] {
        let [end, output, last, state] = ["END", "O", "L", "S"].map(|n| format!("{n}{t}"));
        inits.push((end.clone(), int64(&[1], &[t + 1])));
        let mut upto = attending(CONTRIB, [2; 3], inputs, &[&output, &last], &[]);
        for name in upto.inputs.iter_mut().filter(|n| !n.is_empty()) {
            if name == "P" {
                *name = past.into();
                continue;
            }
            let part = format!("{name}{t}");
            nodes.push(node("Slice", &[name, "ZERO", &end, "ONE"], &[&part], &[]));
            *name = part;
        }
        nodes.push(upto);
        nodes.push(node("Unsqueeze", &[&last, "AT"], &[&state], &[]));
    }
    (inits, nodes)
}

/// Every token's state, and a window of the last ones, each as onnxruntime's
/// states after the tokens up to it.
fn trajectories(add: &mut impl FnMut(&str, Spec)) {
    let heads = [2; 3];
    let [batch, tokens, width, depth] = SIZES;
    let inputs = operands(heads, "PDR");
    let state = |t: i64| format!("S{t}");
    let every = attending("LinearAttention", heads, &inputs, &["O", "F", "Y"], &[]);
    let parts: Vec<String> = (0..tokens).map(state).collect();
    add(
        "LinearAttentionStates",
        judged(
            Spec::new(&inputs, vec![every]).opset(29),
            after_each(&inputs, "P", 1),
            &parts,
            1,
        ),
    );
    for window in [1, 2, 5] {
        let past = ("P", apart(&[window, batch, heads[2], width, depth], 3));
        let given = with(inputs.clone(), &[past]);
        let attrs = [("state_window", i(window))];
        let case = Spec::new(
            &given,
            vec![attending(CONTRIB, heads, &given, &["O", "Y"], &attrs)],
        );
        let (mut inits, mut nodes) = after_each(&inputs, "PAST", 0);
        // "only slot W-1 is read".
        inits.push(("LAST".into(), int64(&[], &[window - 1])));
        nodes.insert(0, node("Gather", &["P", "LAST"], &["PAST"], &[]));
        let mut parts = Vec::new();
        if window > tokens {
            let dims = [window - tokens, batch, heads[2], width, depth];
            inits.push(("NONE".into(), floats(&dims, &vec![0.0; count(&dims)])));
            parts.push("NONE".into());
        }
        parts.extend(((tokens - window).max(0)..tokens).map(state));
        add(
            &format!("ContribLinearAttentionWindow{window}"),
            judged(case, (inits, nodes), &parts, 0),
        );
    }
}

/// Operand `at` of `n`, which `given` holds: its elements as the node reads
/// them, rounded to a half where the case casts it to one, named `H` and its own
/// name.
fn read(n: &Node, given: &Named, at: usize) -> Option<Reals> {
    let name = n.inputs.get(at).filter(|name| !name.is_empty())?;
    let is_own = given.iter().any(|(own, _)| own == name);
    let own = if is_own { name } else { &name[1..] };
    let (t, elements) = operand(given, own);
    let data = elements.reals().into_iter();
    Some(Reals {
        dims: t.dims.clone(),
        data: data.map(|v| rounded(v, !is_own)).collect(),
    })
}

/// `v` as an f32, or as the half of it.
fn rounded(v: f64, is_half: bool) -> f64 {
    let single = v as f32;
    if is_half {
        f64::from(f16::from_f32(single))
    } else {
        f64::from(single)
    }
}

/// The node of `c` that `definition` computes, and whether it does over halves.
fn defined_node<'a>(c: &'a Spec, op: &str) -> (&'a Node, bool) {
    let n = c.nodes.iter().find(|n| n.op == op);
    let n = n.expect("the case holds the node");
    (n, n.inputs[0].len() > 1)
}

fn number(n: &Node, name: &str, fallback: f64) -> f64 {
    match n.attr(name) {
        Some(Attr::Float(v)) => *v,
        Some(Attr::Int(v)) => *v as f64,
        _ => fallback,
    }
}

fn text<'a>(n: &'a Node, name: &str, fallback: &'a str) -> &'a str {
    match n.attr(name) {
        Some(Attr::Str(v)) => v,
        _ => fallback,
    }
}

/// What `GatedDeltaNet` computes from, its tokens one after another.
struct Net {
    /// The tokens of each request.
    requests: Vec<std::ops::Range<usize>>,
    /// How many heads the query and the key have, and the value.
    shared: usize,
    states: usize,
    width: usize,
    depth: usize,
    query: Vec<f64>,
    key: Vec<f64>,
    value: Vec<f64>,
    /// `g_t` for each head, or for each element of its key.
    log_kept: Option<Vec<f64>>,
    rate: Option<Vec<f64>>,
    /// `[batch, states, depth, width]`, which `run` leaves at the last token's.
    state: Vec<f64>,
    scale: f64,
}

/// What each token of a `Net` gives.
#[derive(Default)]
struct Ran {
    output: Vec<f64>,
    kept: Vec<f64>,
    delta: Vec<f64>,
}

impl Net {
    /// The heads of a packed row that `rows` holds one after another.
    fn unpack(&mut self, rows: &[f64]) {
        let one = self.shared * self.width;
        for row in rows.chunks(2 * one + self.states * self.depth) {
            self.query.extend(&row[..one]);
            self.key.extend(&row[one..2 * one]);
            self.value.extend(&row[2 * one..]);
        }
    }

    /// "L2-normalizes each query and key head vector", none of which is of zeros.
    fn normalize(&mut self) {
        let heads = self.query.chunks_mut(self.width);
        for head in heads.chain(self.key.chunks_mut(self.width)) {
            let norm = head.iter().map(|v| v * v).sum::<f64>().sqrt();
            for v in head {
                *v /= norm;
            }
        }
    }

    /// `S_t = exp(g_t) S_{t-1} + k_t (beta_t (v_t - exp(g_t) S_{t-1}^T k_t))^T`
    /// and `o_t = scale * S_t^T q_t`.
    fn run(&mut self) -> Ran {
        let [width, depth] = [self.width, self.depth];
        let heads = self.query.len() / (self.shared * width) * self.states;
        let mut ran = Ran::default();
        for (batch, tokens) in self.requests.iter().enumerate() {
            for at in tokens.start * self.states..tokens.end * self.states {
                let [token, head] = [at / self.states, at % self.states];
                let shared = token * self.shared + head * self.shared / self.states;
                let own = shared * width..(shared + 1) * width;
                let [q, k] = [&self.query[own.clone()], &self.key[own]];
                let kept: Vec<f64> = match &self.log_kept {
                    Some(g) => g.chunks(g.len() / heads).nth(at).expect("a head decays"),
                    None => &[0.0],
                }
                .iter()
                .map(|g| g.exp())
                .collect();
                for v in 0..depth {
                    let row = ((batch * self.states + head) * depth + v) * width;
                    let row = &mut self.state[row..row + width];
                    for (i, s) in row.iter_mut().enumerate() {
                        *s *= kept[i % kept.len()];
                    }
                    let dot = |row: &[f64], x: &[f64]| -> f64 {
                        row.iter().zip(x).map(|(s, x)| s * x).sum()
                    };
                    let value = self.value[at * depth + v];
                    let delta = match &self.rate {
                        Some(rate) => rate[at] * (value - dot(row, k)),
                        None => value,
                    };
                    for (s, k) in row.iter_mut().zip(k) {
                        *s += k * delta;
                    }
                    ran.output.push(self.scale * dot(row, q));
                    ran.delta.push(delta);
                }
                ran.kept.extend(kept);
            }
        }
        ran
    }

    /// The updates of the first `capacity` tokens of each request: "all decay
    /// values, then all keys, then all deltas". Those of no token are zeros, which
    /// a case hides.
    fn update(&self, ran: &Ran, capacity: usize) -> Reals {
        let total = self.value.len() / (self.states * self.depth);
        let mut data = Vec::new();
        for tokens in &self.requests {
            for part in [&ran.kept, &self.key, &ran.delta] {
                let size = part.len() / total;
                let section = data.len() + capacity * size;
                let end = tokens.end.min(tokens.start + capacity);
                data.extend(&part[tokens.start * size..end * size]);
                data.resize(section, 0.0);
            }
        }
        let batch = self.requests.len();
        Reals {
            dims: vec![batch as i64, (data.len() / batch) as i64],
            data,
        }
    }

    /// The states after the last token `run` took.
    fn last(self) -> Reals {
        let dims = [self.requests.len(), self.states, self.depth, self.width];
        Reals {
            dims: dims.map(|extent| extent as i64).to_vec(),
            data: self.state,
        }
    }
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

/// `g = -exp(a_log) * Softplus(decay + dt_bias)`.
fn softplus_gate(a_log: f64, raw: f64) -> f64 {
    -a_log.exp() * raw.exp().ln_1p()
}

/// The `scale` of `n`: "When 0.0 (default) uses `1/sqrt(head_size_qk)`".
fn scale_of(n: &Node, width: usize) -> f64 {
    match number(n, "scale", 0.0) {
        0.0 => 1.0 / (width as f64).sqrt(),
        scale => scale,
    }
}

/// The one of its `outputs` that `n` calls `Y`, or `U` where the case shows only
/// what its mask keeps of it.
fn asked(n: &Node, given: &Named, outputs: Vec<Reals>) -> Values {
    let at = n.outputs.iter().rposition(|o| !o.starts_with('Z'));
    let y = outputs
        .into_iter()
        .nth(at.expect("the case asks for an output"))
        .expect("the node gives the output");
    let mut data = y.data;
    if n.outputs.iter().any(|o| o == "U") {
        for (v, m) in data.iter_mut().zip(operand(given, "MASK").1.floats()) {
            *v *= m;
        }
    }
    Values {
        dims: y.dims,
        data: Elements::Float(data.iter().map(|v| rounded(*v, false)).collect()),
    }
}

const NET: &str = "com.microsoft.GatedDeltaNet";

/// `GatedDeltaNet`, from its documentation.
fn net_exact(c: &Spec, given: &Named) -> Values {
    let (n, is_half) = defined_node(c, NET);
    let read = |at: usize| read(n, given, at);
    let query = read(0).expect("a query is given");
    let state = read(6);
    let packed = n.inputs[1].is_empty();
    let last = |r: &Reals, at: usize| r.dims[r.dims.len() - at] as usize;
    let [states, depth, width, shared] = if packed {
        let s = state.as_ref().expect("packed rows need a state");
        let [states, depth, width] = [last(s, 3), last(s, 2), last(s, 1)];
        let shared = (last(&query, 1) - states * depth) / (2 * width);
        [states, depth, width, shared]
    } else {
        let value = read(2).expect("a value is given");
        let [states, depth] = [last(&value, 2), last(&value, 1)];
        [states, depth, last(&query, 1), last(&query, 2)]
    };
    let lead = query.dims.len() - if packed { 1 } else { 2 };
    let total = count(&query.dims[..lead]);
    let requests: Vec<_> = if let Some(sums) = read(3) {
        let bounds = sums.data.windows(2);
        bounds.map(|w| w[0] as usize..w[1] as usize).collect()
    } else {
        let state = state.as_ref().expect("even packing needs a state");
        evenly(state.dims[0] as usize, total)
    };
    let zeros = vec![0.0; requests.len() * states * depth * width];
    let mut net = Net {
        requests,
        shared,
        states,
        width,
        depth,
        query: Vec::new(),
        key: Vec::new(),
        value: Vec::new(),
        log_kept: None,
        rate: None,
        state: state.map_or(zeros, |s| s.data),
        scale: scale_of(n, width),
    };
    if packed {
        net.unpack(&query.data);
    } else {
        net.query = query.data;
        net.key = read(1).expect("a key is given").data;
        net.value = read(2).expect("a value is given").data;
    }
    if number(n, "qk_l2_norm", 0.0) != 0.0 {
        net.normalize();
    }
    let rule = text(n, "update_rule", "gated_delta");
    if rule.starts_with("gated") {
        net.log_kept = Some(gates(n, given, states, total));
    }
    if rule.ends_with("delta") {
        let beta = read(5).expect("a rate is given").data;
        net.rate = Some(match text(n, "beta_activation", "none") {
            "sigmoid" => beta.into_iter().map(sigmoid).collect(),
            _ => beta,
        });
    }
    let ran = net.run();
    let mut update = net.update(&ran, number(n, "state_update_capacity", 0.0) as usize);
    // "When zero, transition capture is disabled, capture_count is ignored,
    // state_update is zero-filled".
    if read(10).is_some_and(|active| active.data == [0.0]) {
        update.data.fill(0.0);
    }
    let output = Reals {
        dims: [&query.dims[..lead], &[states as i64, depth as i64]].concat(),
        data: ran.output.iter().map(|v| rounded(*v, is_half)).collect(),
    };
    asked(n, given, vec![output, net.last(), update])
}

/// The tokens of each of `batch` requests of as many, `total` in all.
fn evenly(batch: usize, total: usize) -> Vec<std::ops::Range<usize>> {
    let each = total / batch;
    (0..batch).map(|b| b * each..(b + 1) * each).collect()
}

/// The `g_t` of each head of a `GatedDeltaNet`'s tokens, or of each element of
/// its key.
fn gates(n: &Node, given: &Named, states: usize, total: usize) -> Vec<f64> {
    let read = |at: usize| read(n, given, at).map(|r| r.data);
    let raw = read(4).expect("a decay is given");
    let gate = text(n, "gate_activation", "none");
    if gate == "none" {
        return raw;
    }
    let a_log = read(7).expect("a gate has an a_log");
    let bias = read(8).expect("a gate has a bias");
    let lower = number(n, "gate_lower_bound", -5.0);
    let token = raw.len() / total;
    let each = token / states;
    raw.iter()
        .enumerate()
        .map(|(at, raw)| {
            let own = at % token;
            let a_log = a_log[own / each];
            let line = raw + bias[own * bias.len() / token];
            if gate == "softplus" {
                softplus_gate(a_log, line)
            } else {
                lower * sigmoid(a_log.exp() * line)
            }
        })
        .collect()
}

/// `op` of the operands `given`, each in the place `order` gives its name, whose
/// output `at` is `Y`.
fn placed(
    op: &str,
    order: &[&str],
    given: &[(&'static str, T)],
    at: usize,
    attrs: &[(&'static str, Attr)],
) -> Spec {
    let is_given = |name: &str| given.iter().any(|(n, _)| *n == name);
    let names: Vec<&str> = order
        .iter()
        .map(|name| if is_given(name) { *name } else { "" })
        .collect();
    let required = if op == MIXER { 3 } else { 1 };
    let outputs: Vec<String> = (0..required.max(at + 1))
        .map(|o| if o == at { "Y".into() } else { format!("Z{o}") })
        .collect();
    let outputs: Vec<&str> = outputs.iter().map(String::as_str).collect();
    let (fed, held): (Given, Given) = given.iter().cloned().partition(|(_, t)| t.ty == FLOAT);
    Spec::new(&fed, vec![node(op, &names, &outputs, attrs)])
        .inits(&held)
        .microsoft()
}

/// The case `c`, whose `Y` is an update of `capacity` tokens a request, showing
/// only the `captured` ones of each: "consumers must read only the captured
/// prefix". Each section holds as many elements a token as `sizes` says.
fn captured(mut c: Spec, capacity: i64, captured: &[i64], sizes: &[i64]) -> Spec {
    let mut mask = Vec::new();
    for kept in captured {
        for size in sizes {
            mask.extend((0..capacity * size).map(|at| f64::from(at < kept * size)));
        }
    }
    let dims = [captured.len() as i64, capacity * sizes.iter().sum::<i64>()];
    c.inits.push(("MASK".into(), floats(&dims, &mask)));
    let update = c.nodes[0].outputs.last_mut().expect("a node has outputs");
    *update = "U".into();
    c.nodes.push(node("Mul", &["U", "MASK"], &["Y"], &[]));
    c
}

/// The `capture_count` of each request.
fn counts(n: &[i64]) -> (&'static str, T) {
    ("N", integers(INT32, &[n.len() as i64], n))
}

/// `GatedDeltaNet` of the operands `given`, whose output `at` is `Y`.
fn net(given: &[(&'static str, T)], at: usize, attrs: &[(&'static str, Attr)]) -> Spec {
    let order = ["Q", "K", "V", "C", "D", "B", "P", "A", "T", "N", "O"];
    placed(NET, &order, given, at, attrs).exact(net_exact)
}

/// The tokens of a `GatedDeltaNet`, whose first axes are `lead`: two heads of 2
/// in the query and the key, which 4 of 3 in the value share.
fn tokens(lead: &[i64]) -> Given {
    let of = |rest: &[i64], from: usize| apart(&[lead, rest].concat(), from);
    vec![
        ("Q", of(&[2, 2], 0)),
        ("K", of(&[2, 2], 1)),
        ("V", of(&[4, 3], 2)),
        ("D", of(&[4], 3)),
        ("B", of(&[4], 4)),
    ]
}

/// The states of `batch` requests of `tokens`.
fn past(batch: i64) -> (&'static str, T) {
    ("P", apart(&[batch, 4, 3, 2], 5))
}

fn nets(add: &mut impl FnMut(&str, Spec)) {
    let even = with(tokens(&[6]), &[past(2)]);
    for (rule, spelled) in RULES {
        let mut given = even.clone();
        given.retain(|(n, _)| match *n {
            "D" => rule.starts_with("Gated"),
            "B" => rule.ends_with("Delta"),
            _ => true,
        });
        let attrs = [("update_rule", s(spelled))];
        add(&format!("GatedDeltaNet{rule}"), net(&given, 0, &attrs));
    }
    let by_key = with(even.clone(), &[("D", apart(&[6, 4, 2], 3))]);
    add("GatedDeltaNetState", net(&by_key, 1, &[("scale", f(0.5))]));
    add("GatedDeltaNetScaled", net(&by_key, 0, &[("scale", f(0.5))]));
    let held = ["Q", "K", "V", "D", "B"].map(|n| (n, FLOAT16));
    for (name, at) in [("", 0), ("State", 1)] {
        add(
            &format!("GatedDeltaNetHalf{name}"),
            narrowed(net(&even, at, &[]), &held),
        );
    }
    let bounds = ("C", integers(INT32, &[4], &[0, 2, 2, 5]));
    let ragged = with(tokens(&[5]), &[bounds]);
    add("GatedDeltaNetRagged", net(&ragged, 0, &[]));
    let ragged = with(ragged, &[past(3)]);
    add("GatedDeltaNetRaggedState", net(&ragged, 1, &[]));

    let capturing = |c: i64| [("state_update_capacity", i(c)), ("qk_l2_norm", i(1))];
    let given = with(even.clone(), &[counts(&[1, 2])]);
    add(
        "GatedDeltaNetUpdate",
        captured(net(&given, 2, &capturing(2)), 2, &[1, 2], &[4, 4, 12]),
    );
    let given = with(by_key, &[counts(&[3, 9])]);
    add(
        "GatedDeltaNetUpdateKeyDecay",
        captured(net(&given, 2, &capturing(4)), 4, &[3, 3], &[8, 4, 12]),
    );
    let given = with(ragged, &[counts(&[2, 1, 9])]);
    add(
        "GatedDeltaNetUpdateRagged",
        captured(net(&given, 2, &capturing(3)), 3, &[2, 0, 3], &[4, 4, 12]),
    );
    let inactive = ("O", integers(INT32, &[1], &[0]));
    let given = with(even, &[counts(&[2, 2]), inactive]);
    add("GatedDeltaNetUpdateInactive", net(&given, 2, &capturing(2)));
    activated(add);
}

/// `GatedDeltaNet` with its gates and its norm "fused".
fn activated(add: &mut impl FnMut(&str, Spec)) {
    let attrs = |gate: &str| {
        [
            ("qk_l2_norm", i(1)),
            ("gate_activation", s(gate)),
            ("beta_activation", s("sigmoid")),
            ("gate_lower_bound", f(-2.0)),
        ]
    };
    let more = [past(2), ("A", apart(&[4], 6)), ("T", apart(&[4], 7))];
    let batched = with(tokens(&[2, 3]), &more);
    add("GatedDeltaNetBatched", net(&batched, 0, &attrs("softplus")));
    let packed = |lead: &[i64]| {
        let mut given = with(tokens(lead), &more);
        given.retain(|(n, _)| !["K", "V"].contains(n));
        with(given, &[("Q", apart(&[lead, &[20]].concat(), 0))])
    };
    add(
        "GatedDeltaNetPacked",
        net(&packed(&[6]), 0, &attrs("sigmoid")),
    );
    add(
        "GatedDeltaNetPackedBatched",
        net(&packed(&[2, 3]), 1, &attrs("softplus")),
    );
    let by_key = with(tokens(&[6]), &more);
    let by_key = with(by_key, &[("D", apart(&[6, 4, 2], 3))]);
    add("GatedDeltaNetKeyDecay", net(&by_key, 0, &attrs("softplus")));
    for (name, dims) in [("", vec![4, 2]), ("Flat", vec![8])] {
        let given = with(by_key.clone(), &[("T", apart(&dims, 7))]);
        add(
            &format!("GatedDeltaNetKeyBias{name}"),
            net(&given, 0, &attrs("sigmoid")),
        );
    }
}

const MIXER: &str = "com.microsoft.GatedDeltaNetMixer";

/// `GatedDeltaNetMixer`, from the composition its documentation writes.
fn mixer_exact(c: &Spec, given: &Named) -> Values {
    let (n, is_half) = defined_node(c, MIXER);
    let get = |at: usize| read(n, given, at).expect("the operand is given");
    // An operand of its own, or what follows `first` elements of each row.
    let second_half = |whole: usize, apart: usize, first: usize| {
        if let Some(own) = read(n, given, apart) {
            return own.data;
        }
        let whole = get(whole);
        let rows = whole.data.chunks(whole.dims[2] as usize);
        rows.flat_map(|row| row[first..].to_vec()).collect()
    };
    let [projected, weight, conv, state] = [0, 4, 6, 7].map(get);
    let [a_log, bias, norm] = [8, 9, 10].map(|at| get(at).data);
    let [batch, steps] = [projected.dims[0], projected.dims[1]].map(|e| e as usize);
    let channels = weight.dims[0] as usize;
    let [states, depth, width] = [a_log.len(), norm.len(), state.dims[3] as usize];
    let shared = (channels - states * depth) / (2 * width);
    let rows: Vec<&[f64]> = projected
        .data
        .chunks(projected.dims[2] as usize)
        .map(|row| &row[..channels])
        .collect();
    let shift = read(n, given, 5).map_or(vec![0.0; channels], |b| b.data);
    let (convolved, history) = convolved(&rows, &weight, &shift, &conv);

    let raw = get(2);
    let raw = raw.data.chunks(raw.dims[2] as usize);
    let log_kept = raw.flat_map(|row| {
        let heads = row[..states].iter().zip(&bias).zip(&a_log);
        heads.map(|((raw, bias), a_log)| softplus_gate(*a_log, raw + bias))
    });
    let mut net = Net {
        requests: evenly(batch, batch * steps),
        shared,
        states,
        width,
        depth,
        query: Vec::new(),
        key: Vec::new(),
        value: Vec::new(),
        log_kept: Some(log_kept.collect()),
        rate: Some(second_half(2, 3, states).into_iter().map(sigmoid).collect()),
        state: state.data,
        scale: scale_of(n, width),
    };
    let convolved: Vec<f64> = convolved.iter().map(|v| rounded(*v, is_half)).collect();
    net.unpack(&convolved);
    net.normalize();
    let ran = net.run();
    let capacity = number(n, "state_update_capacity", 0.0) as usize;
    let update = net.update(&ran, capacity);

    let gate = second_half(0, 1, channels);
    let heads: Vec<f64> = ran.output.iter().map(|v| rounded(*v, is_half)).collect();
    let turned = number(n, "transpose_value_heads", 0.0) != 0.0;
    let group = states / shared;
    let mut output = vec![0.0; gate.len()];
    for (at, head) in heads.chunks(depth).enumerate() {
        let [token, h] = [at / states, at % states];
        let place = if turned {
            h % group * shared + h / group
        } else {
            h
        };
        let mean = head.iter().map(|v| v * v).sum::<f64>() / depth as f64;
        let by = (mean + number(n, "epsilon", 1e-6)).sqrt();
        for (e, v) in head.iter().enumerate() {
            let own = (token * states + place) * depth + e;
            let opened = match text(n, "norm_activation", "silu") {
                "sigmoid" => sigmoid(gate[own]),
                _ => gate[own] * sigmoid(gate[own]),
            };
            output[own] = rounded(v / by * norm[e] * opened, is_half);
        }
    }
    let mut leading = Vec::new();
    for request in rows.chunks(steps) {
        let end = leading.len() + capacity * channels;
        leading.extend(request.iter().take(capacity).copied().flatten());
        leading.resize(end, 0.0);
    }
    let of = |dims: [usize; 3], data| Reals {
        dims: dims.map(|extent| extent as i64).to_vec(),
        data,
    };
    let outputs = vec![
        of([batch, steps, states * depth], output),
        Reals {
            dims: conv.dims,
            data: history,
        },
        net.last(),
        of([batch, capacity, channels], leading),
        update,
    ];
    asked(n, given, outputs)
}

/// The causal convolution of `rows`, the channels of each batch's tokens, by a
/// kernel for each channel over the `history` before them, through a `SiLU`, by
/// token; and the history after the last.
fn convolved(
    rows: &[&[f64]],
    weight: &Reals,
    bias: &[f64],
    history: &Reals,
) -> (Vec<f64>, Vec<f64>) {
    let taps = weight.dims[2] as usize;
    let length = history.dims[2] as usize;
    let channels = bias.len();
    let steps = rows.len() / history.dims[0] as usize;
    let mut convolved = vec![0.0; rows.len() * channels];
    let mut left = Vec::new();
    for (at, before) in history.data.chunks(length).enumerate() {
        let [batch, channel] = [at / channels, at % channels];
        let own = &rows[batch * steps..(batch + 1) * steps];
        let line: Vec<f64> = before
            .iter()
            .copied()
            .chain(own.iter().map(|row| row[channel]))
            .collect();
        let kernel = &weight.data[channel * taps..(channel + 1) * taps];
        for step in 0..steps {
            let read = &line[length + step + 1 - taps..];
            let sum: f64 = kernel.iter().zip(read).map(|(w, x)| w * x).sum();
            let y = sum + bias[channel];
            convolved[(batch * steps + step) * channels + channel] = y * sigmoid(y);
        }
        left.extend(&line[steps..]);
    }
    (convolved, left)
}

/// The mixer of 2 batches of 3 tokens over the heads of `tokens`, and a
/// convolution by 3 over their 20 channels.
fn mixers(add: &mut impl FnMut(&str, Spec)) {
    let mixer = |given: &Given, at: usize, attrs: &[(&'static str, Attr)]| {
        let order = ["X", "Z", "D", "B", "W", "I", "C", "P", "A", "T", "R", "N"];
        placed(MIXER, &order, given, at, attrs).exact(mixer_exact)
    };
    let joined: Given = vec![
        ("X", apart(&[2, 3, 32], 0)),
        ("D", apart(&[2, 3, 8], 1)),
        ("W", apart(&[20, 1, 3], 2)),
        ("I", apart(&[20], 3)),
        ("C", apart(&[2, 20, 2], 4)),
        past(2),
        ("A", apart(&[4], 6)),
        ("T", apart(&[4], 7)),
        ("R", apart(&[3], 8)),
    ];
    add("GatedDeltaNetMixer", mixer(&joined, 0, &[]));
    let mut split = with(
        joined.clone(),
        &[
            ("X", apart(&[2, 3, 20], 0)),
            ("Z", apart(&[2, 3, 12], 7)),
            ("D", apart(&[2, 3, 4], 1)),
            ("B", apart(&[2, 3, 4], 5)),
        ],
    );
    split.retain(|(n, _)| *n != "I");
    let attrs = [
        ("norm_activation", s("sigmoid")),
        ("transpose_value_heads", i(1)),
        ("scale", f(0.5)),
        ("epsilon", f(0.125)),
    ];
    add("GatedDeltaNetMixerApart", mixer(&split, 0, &attrs));
    add("GatedDeltaNetMixerConvState", mixer(&joined, 1, &[]));
    add("GatedDeltaNetMixerState", mixer(&joined, 2, &[]));
    let long = with(joined.clone(), &[("C", apart(&[2, 20, 4], 4))]);
    let length = [("state_length", i(4))];
    add("GatedDeltaNetMixerLong", mixer(&long, 0, &length));
    add("GatedDeltaNetMixerLongState", mixer(&long, 1, &length));
    let capturing = |c: i64| [("state_update_capacity", i(c))];
    let given = with(joined.clone(), &[counts(&[1, 2])]);
    for capacity in [2, 4] {
        add(
            &format!("GatedDeltaNetMixerConvUpdate{capacity}"),
            mixer(&given, 3, &capturing(capacity)),
        );
    }
    add(
        "GatedDeltaNetMixerUpdate",
        captured(mixer(&given, 4, &capturing(2)), 2, &[1, 2], &[4, 4, 12]),
    );
    let held = ["X", "D", "W", "I", "C", "R"].map(|n| (n, FLOAT16));
    add(
        "GatedDeltaNetMixerHalf",
        narrowed(mixer(&joined, 0, &[]), &held),
    );
}

/// `GatedDeltaNetStateReplay`, from the loop its documentation writes.
fn replay_exact(c: &Spec, given: &Named) -> Values {
    let of = |name| operand(given, name).1;
    let [source, capsule] = ["S", "C"].map(|name| {
        let fed = of(name).floats().iter();
        fed.map(|v| rounded(*v, false)).collect::<Vec<f64>>()
    });
    let (destination, elements) = operand(given, "D");
    let mut data = elements.floats().to_vec();
    let [
        from,
        to,
        decays,
        keys,
        deltas,
        states,
        depth,
        width,
        shared,
        capacity,
        count,
    ] = of("AT")
        .ints()
        .iter()
        .map(|v| *v as usize)
        .collect::<Vec<_>>()[..]
    else {
        panic!("the metadata of {} holds 11", c.nodes[0].op)
    };
    let by_key = keys - decays == capacity * states * width;
    for at in 0..states * depth * width {
        let [h, v, i] = [at / width / depth, at / width % depth, at % width];
        let mut s = source[from + at];
        for t in 0..count {
            s *= capsule[decays
                + if by_key {
                    (t * states + h) * width + i
                } else {
                    t * states + h
                }];
            let key = (t * shared + h * shared / states) * width + i;
            s += capsule[keys + key] * capsule[deltas + (t * states + h) * depth + v];
        }
        data[to + at] = s;
    }
    Values {
        dims: destination.dims.clone(),
        data: Elements::Float(data.iter().map(|v| rounded(*v, false)).collect()),
    }
}

/// Two of the 3 tokens a capsule holds, over 4 states of 3 by 2 which 2 key
/// heads share.
fn replays(add: &mut impl FnMut(&str, Spec)) {
    for (name, each) in [("", 1), ("KeyDecay", 2)] {
        let keys = 3 + 3 * 4 * each;
        let deltas = keys + 3 * 2 * 2;
        let inputs = [
            ("S", apart(&[30], 0)),
            ("C", apart(&[deltas + 3 * 4 * 3 + 1], 1)),
            ("D", apart(&[40], 2)),
        ];
        let places = [5, 9, 3, keys, deltas, 4, 3, 2, 2, 3, 2];
        add(
            &format!("GatedDeltaNetStateReplay{name}"),
            Spec::new(
                &inputs,
                super::one(
                    "com.microsoft.GatedDeltaNetStateReplay",
                    &["S", "C", "D", "AT"],
                    &[],
                ),
            )
            .inits(&[("AT", int64(&[11], &places))])
            .microsoft()
            .exact(replay_exact),
        );
    }
}
