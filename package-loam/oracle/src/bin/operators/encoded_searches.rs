//! The cases of the searches whose decoder reads what an encoder gives.

use loam_oracle::model::{Attr, Dim, FLOAT, INT32, Node, node, value_info};
use loam_oracle::onnx::ValueInfoProto;

use super::recurrence::region;
use super::searches::{Asked, PROMPTS, VOCABULARY, whole};
use super::{Spec, T, floats, i, int64, ints, named, to};

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    let plain = Stack::default();
    let shown = Stack {
        reads_states: true,
        ..plain
    };
    let apart = Stack {
        is_apart: true,
        ..plain
    };
    let start = [("decoder_start_token_id", i(2))];
    add("BeamSearchEncoded", plain.asked("", &[], &start, 0));
    add("BeamSearchEncodedScores", plain.asked("", &[], &start, 1));
    add(
        "BeamSearchEncodedEveryScore",
        plain.asked("", &[], &start, 2),
    );
    add("BeamSearchEncodedStates", shown.asked("", &[], &start, 1));
    add("BeamSearchEncodedApart", apart.asked("", &[], &start, 1));
    let mask = ("open", whole(&[2, 3], &[1, 1, 0, 1, 0, 1]));
    add(
        "BeamSearchEncodedMask",
        plain.asked("_ _ _ open", &[mask], &start, 1),
    );

    let plain = Stack {
        hears: true,
        ..plain
    };
    let starts = ("starts", whole(&[2, 2], &[1, 3, 2, 4]));
    let cool = ("cool", floats(&[1], &[2.0]));
    let again = ("again", floats(&[1], &[1.5]));
    let rest = "again _ _ _ starts _ _ _ cool";
    let held = [again, starts.clone(), cool];
    add("WhisperBeamSearch", plain.asked("", &[], &start, 1));
    add(
        "WhisperBeamSearchStarts",
        plain.asked("_ _ _ _ starts", &[starts], &[], 0),
    );
    add("WhisperBeamSearchCool", plain.asked(rest, &held, &start, 1));
    add(
        "WhisperBeamSearchCoolEveryScore",
        plain.asked(rest, &held, &start, 2),
    );
}

/// An encoder and a decoder of two layers of one head. Of the first layer the
/// keys are the tokens, and the values half of them; of the second, the other
/// way around. The scores are the row `Table` holds of the token, moved by the
/// mean of the first layer's keys and by the mean of the encoder's values, those
/// its mask bars as 0.
#[derive(Clone, Copy, Default)]
struct Stack {
    /// Whisper's encoder reads features, and no mask.
    hears: bool,
    /// The decoder reads the encoder's last states too.
    reads_states: bool,
    /// The encoder reads no token of the decoder's.
    is_apart: bool,
}

const LAYERS: usize = 2;

fn cache(name: &str, length: &'static str) -> ValueInfoProto {
    let [batch, one] = [Dim::Param("batch"), Dim::Value(1)];
    let dims = [batch, one.clone(), Dim::Param(length), one];
    value_info(name, FLOAT, Some(&dims))
}

/// The keys and the values of each layer.
fn caches(time: &str, part: &str, length: &'static str) -> Vec<ValueInfoProto> {
    let named = |layer| ["key", "value"].map(|kind| format!("{time}_{kind}_{part}_{layer}"));
    let names = (0..LAYERS).flat_map(named);
    names.map(|name| cache(&name, length)).collect()
}

fn ids(name: &str, length: &'static str) -> ValueInfoProto {
    let dims = [Dim::Param("batch"), Dim::Param(length)];
    value_info(name, INT32, Some(&dims))
}

fn logits() -> ValueInfoProto {
    let scored = [
        Dim::Param("batch"),
        Dim::Param("sequence"),
        Dim::Value(VOCABULARY),
    ];
    value_info("logits", FLOAT, Some(&scored))
}

fn states() -> ValueInfoProto {
    let dims = [Dim::Param("batch"), Dim::Param("read"), Dim::Value(1)];
    value_info("encoder_hidden_states", FLOAT, Some(&dims))
}

/// The keys and the values of `tokens`, `{prefix}key_{part}_0` and so on.
fn kept(tokens: &str, prefix: &str, part: &str) -> [Node; 5] {
    let named = |kind, layer| format!("{prefix}{kind}_{part}_{layer}");
    let [float, key, value] = [format!("{tokens}_held"), named("key", 0), named("value", 0)];
    [
        node("Cast", &[tokens], &[&float], &[to(FLOAT)]),
        node("Unsqueeze", &[&float, "Sides"], &[&key], &[]),
        node("Mul", &[&key, "Half"], &[&value], &[]),
        node("Identity", &[&value], &[&named("key", 1)], &[]),
        node("Identity", &[&key], &[&named("value", 1)], &[]),
    ]
}

impl Stack {
    /// A search over the stack, from the operands `rest` after the penalty and
    /// the attributes `more`.
    fn asked(
        self,
        rest: &str,
        held: &[(&'static str, T)],
        more: &[(&'static str, Attr)],
        at: usize,
    ) -> Spec {
        let mut given = vec![
            ("most", whole(&[1], &[9])),
            ("least", whole(&[1], &[0])),
            ("beams", whole(&[1], &[3])),
            ("returned", whole(&[1], &[2])),
            ("penalty", floats(&[1], &[1.0])),
        ];
        given.extend_from_slice(held);
        let [op, model] = if self.hears {
            ["com.microsoft.WhisperBeamSearch", "2"]
        } else {
            ["com.microsoft.BeamSearch", "1"]
        };
        let mut attrs = vec![
            ("model_type", i(model.parse().expect("a number"))),
            ("encoder", self.encoder()),
            ("decoder", self.decoder()),
        ];
        attrs.extend_from_slice(more);
        let mut spec = Asked {
            op,
            seed: 3,
            prompt: PROMPTS,
            rest: format!("most least beams returned penalty {rest}").trim_end(),
            held: &given,
            attrs: &attrs,
            at,
        }
        .spec();
        spec.inits.extend(named(&[
            ("Sides", int64(&[2], &[1, 3])),
            ("Half", floats(&[], &[0.5])),
        ]));
        if self.hears {
            // The tokens as one feature of each frame.
            let heard = [
                node("Cast", &["A"], &["heard"], &[to(FLOAT)]),
                node("Unsqueeze", &["heard", "One"], &["ids"], &[]),
            ];
            spec.nodes.splice(0..1, heard);
        }
        spec
    }

    /// The scores of `tokens`, whose keys and all before them are
    /// `present_key_self_0`, over the encoder's values `heard`.
    fn scores(self, tokens: &str, heard: &str) -> Vec<Node> {
        let mean = |x: &str, y: &str| {
            let attrs = [("axes", ints(&[1, 2])), ("keepdims", i(0))];
            node("ReduceMean", &[x], &[y], &attrs)
        };
        let mut nodes = if self.hears {
            vec![mean(heard, "sum")]
        } else {
            vec![
                node("Cast", &["encoder_attention_mask"], &["seen"], &[to(FLOAT)]),
                node("Unsqueeze", &["seen", "Sides"], &["weights"], &[]),
                node("Mul", &["weights", heard], &["weighed"], &[]),
                mean("weighed", "sum"),
            ]
        };
        nodes.extend([
            node("Gather", &["Table", tokens], &["row"], &[]),
            mean("present_key_self_0", "level"),
            node("Add", &["level", "sum"], &["moved"], &[]),
            node("Unsqueeze", &["moved", "Last"], &["moves"], &[]),
            node("Mul", &["moves", "Slope"], &["shift"], &[]),
            node("Add", &["row", "shift"], &["logits"], &[]),
        ]);
        nodes
    }

    fn encoder(self) -> Attr {
        let mut inputs = Vec::new();
        let mut nodes = Vec::new();
        let read = if self.hears {
            let features = [Dim::Param("batch"), Dim::Value(1), Dim::Param("read")];
            inputs.push(value_info("encoder_input_ids", FLOAT, Some(&features)));
            // onnxruntime counts what an encoder alone captures among what its
            // decoder is given, so the axis is no initializer.
            let along = [("axes", ints(&[1])), ("keepdims", i(0))];
            nodes.push(node(
                "ReduceMean",
                &["encoder_input_ids"],
                &["frames"],
                &along,
            ));
            "frames"
        } else {
            inputs.extend([
                ids("encoder_input_ids", "read"),
                ids("encoder_attention_mask", "read"),
            ]);
            "encoder_input_ids"
        };
        nodes.extend(kept(read, "present_", "cross"));
        let mut outputs = Vec::new();
        if !self.is_apart {
            inputs.push(ids("decoder_input_ids", "sequence"));
            nodes.extend(kept("decoder_input_ids", "present_", "self"));
            nodes.extend(self.scores("decoder_input_ids", "present_value_cross_0"));
            let held = format!("{read}_held");
            let given = ["encoder_hidden_states"];
            nodes.push(node("Unsqueeze", &[&held, "Last"], &given, &[]));
            outputs.extend([logits(), states()]);
            outputs.extend(caches("present", "self", "total"));
        }
        outputs.extend(caches("present", "cross", "read"));
        region("encoder", &nodes, inputs, outputs)
    }

    fn decoder(self) -> Attr {
        // onnxruntime gives a decoder that declares no length of 1 here every
        // token so far, beside a past that holds them already.
        let one = [Dim::Param("batch"), Dim::Value(1)];
        let mut inputs = vec![value_info("input_ids", INT32, Some(&one))];
        if !self.hears {
            inputs.push(ids("encoder_attention_mask", "read"));
        }
        let mut nodes = kept("input_ids", "own_", "self").to_vec();
        let values = if self.reads_states {
            inputs.push(states());
            // The states are the keys, whose halves are the values.
            nodes.extend([
                node(
                    "Unsqueeze",
                    &["encoder_hidden_states", "Last"],
                    &["states"],
                    &[],
                ),
                node(
                    "Transpose",
                    &["states"],
                    &["keys"],
                    &[("perm", ints(&[0, 2, 1, 3]))],
                ),
                node("Mul", &["keys", "Half"], &["values"], &[]),
            ]);
            "values"
        } else {
            "past_value_cross_0"
        };
        inputs.extend(caches("past", "self", "past"));
        inputs.extend(caches("past", "cross", "read"));
        for layer in 0..LAYERS {
            for kind in ["key", "value"] {
                let name = format!("{kind}_self_{layer}");
                nodes.push(node(
                    "Concat",
                    &[&format!("past_{name}"), &format!("own_{name}")],
                    &[&format!("present_{name}")],
                    &[("axis", i(2))],
                ));
            }
        }
        nodes.extend(self.scores("input_ids", values));
        let mut outputs = vec![logits()];
        outputs.extend(caches("present", "self", "total"));
        region("decoder", &nodes, inputs, outputs)
    }
}
