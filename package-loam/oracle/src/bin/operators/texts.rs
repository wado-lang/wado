//! The cases of the operators on strings. A case feeds and reads integers: a
//! `CategoryMapper` ahead of the operator spells each as a text, and one after
//! it numbers each text the operator writes, where `UNSEEN` stands for a text
//! the case does not expect.

use loam_oracle::model::{Attr, FLOAT, INT64, Node, node, text_tensor};

use super::classical::reals;
use super::{Elements, Spec, T, Values, floats, i, int64, ints, s, to};

const UNSEEN: i64 = -99;

const MAPPER: &str = "ai.onnx.ml.CategoryMapper";
const TOKENIZER: &str = "com.microsoft.Tokenizer";

pub(super) type Attrs<'a> = &'a [(&'static str, Attr)];

pub(super) fn cases(add: &mut impl FnMut(&str, Spec)) {
    mappers(add);
    labels(add);
    joins(add);
    matches(add);
    normalizers(add);
    splits(add);
    separated(add);
    matched(add);
    vectors(add);
}

pub(super) fn strs(texts: &[&str]) -> Attr {
    Attr::Strs(texts.iter().map(|t| (*t).to_string()).collect())
}

/// The numbers `0..` beside each text.
fn table(texts: &[&str]) -> [(&'static str, Attr); 2] {
    let numbers: Vec<i64> = (0..).take(texts.len()).collect();
    [
        ("cats_strings", strs(texts)),
        ("cats_int64s", ints(&numbers)),
    ]
}

/// `x`, integers, as the texts they number.
fn spell(x: &str, texts: &[&str], y: &str) -> Node {
    let [texts, numbers] = table(texts);
    node(
        MAPPER,
        &[x],
        &[y],
        &[texts, numbers, ("default_string", s("?"))],
    )
}

/// `x`, texts, as the places they take in `seen`.
pub(super) fn number(x: &str, seen: &[&str], y: &str) -> Node {
    let [texts, numbers] = table(seen);
    node(
        MAPPER,
        &[x],
        &[y],
        &[texts, numbers, ("default_int64", i(UNSEEN))],
    )
}

/// The texts `fed`, each tensor of its extents, under the names `S0` and `S1`,
/// and `nodes` over them, which compute `Y`.
pub(super) fn over(fed: &[(&[i64], &[&str])], nodes: Vec<Node>) -> Spec {
    let mut inputs = Vec::new();
    let mut all = Vec::new();
    for ((dims, texts), [x, spelled]) in fed.iter().zip([["A", "S0"], ["B", "S1"]]) {
        let mut distinct: Vec<&str> = Vec::new();
        let mut places = Vec::new();
        for text in *texts {
            let at = distinct
                .iter()
                .position(|t| t == text)
                .unwrap_or(distinct.len());
            if at == distinct.len() {
                distinct.push(text);
            }
            places.push(i64::try_from(at).unwrap());
        }
        // A table of no text is no table.
        if distinct.is_empty() {
            distinct.push("");
        }
        inputs.push((x, int64(dims, &places)));
        all.push(spell(x, &distinct, spelled));
    }
    all.extend(nodes);
    beside_texts(Spec::new(&inputs, all)).out(INT64)
}

/// `spec`, whose nodes may be of any domain and compute strings between them.
pub(super) fn beside_texts(spec: Spec) -> Spec {
    let mut spec = spec.opset(20).counted();
    spec.domains = vec![("ai.onnx.ml", 1), ("com.microsoft", 1)];
    spec
}

/// `spec`, of `ai.onnx.ml` at `version`.
fn learned_at(mut spec: Spec, version: i64) -> Spec {
    spec.domains[0].1 = version;
    spec
}

/// `op` over the texts `fed`, whose first output holds the texts `seen`.
fn made(op: &str, dims: &[i64], fed: &[&str], attrs: Attrs, seen: &[&str]) -> Spec {
    let outputs: &[&str] = if op == "StringSplit" {
        &["T", "N"]
    } else {
        &["T"]
    };
    over(
        &[(dims, fed)],
        vec![node(op, &["S0"], outputs, attrs), number("T", seen, "Y")],
    )
}

fn mappers(add: &mut impl FnMut(&str, Spec)) {
    let mapped = |attrs: Attrs| {
        over(
            &[(&[2, 3], &["cat", "dog", "", "Cat", "cat", "鳥"])],
            vec![node(MAPPER, &["S0"], &["Y"], attrs)],
        )
    };
    let cats = [
        ("cats_strings", strs(&["鳥", "cat", ""])),
        ("cats_int64s", ints(&[1 << 40, -3, 0])),
    ];
    let [texts, numbers] = cats.clone();
    add(
        "CategoryMapper",
        mapped(&[texts.clone(), numbers.clone(), ("default_int64", i(7))]),
    );
    add("CategoryMapperDefault", mapped(&cats));
    let twice = [
        ("cats_strings", strs(&["cat", "dog", "cat"])),
        ("cats_int64s", ints(&[1, 2, 3])),
        ("default_int64", i(0)),
    ];
    add("CategoryMapperRepeated", mapped(&twice));
    // Two numbers of one text, and a number the table does not hold.
    let mut back = Spec::new(
        &[("A", int64(&[5], &[5, 6, 7, 6, -1]))],
        vec![
            node(
                MAPPER,
                &["A"],
                &["S"],
                &[
                    ("cats_strings", strs(&["one", "two", "one"])),
                    ("cats_int64s", ints(&[5, 6, 7])),
                ],
            ),
            number("S", &["one", "two", "_Unused"], "Y"),
        ],
    );
    back = back.out(INT64).learned(1).counted();
    add("CategoryMapperText", back);
}

/// The operators of `ai.onnx.ml` whose attributes list strings.
fn labels(add: &mut impl FnMut(&str, Spec)) {
    const ENCODER: &str = "ai.onnx.ml.LabelEncoder";
    let words = ["cat", "dog", "", "cat", "鳥"];
    let from = |attrs: Attrs, version: i64| {
        let nodes = vec![node(ENCODER, &["S0"], &["Y"], attrs)];
        learned_at(over(&[(&[5], &words)], nodes), version)
    };
    // "If a key is repeated, the last key takes precedence", where onnxruntime
    // takes the first.
    let counted = [
        ("keys_strings", strs(&["cat", "鳥", "dog", "cat"])),
        ("values_int64s", ints(&[4, 5, 6, 7])),
        ("default_int64", i(9)),
    ];
    add(
        "LabelEncoderTexts",
        from(&counted, 4).exact(|_, _| Values {
            dims: vec![5],
            data: Elements::Int(vec![7, 6, 9, 7, 5]),
        }),
    );
    let keys = || ("keys_strings", strs(&["cat", "鳥", "dog"]));
    let floated = [keys(), ("values_floats", reals(&[0.5, 1.5, 2.5]))];
    add("LabelEncoderTextsFloat", from(&floated, 2).out(FLOAT));
    let classes = [("classes_strings", strs(&["dog", "cat"]))];
    add("LabelEncoderClasses", from(&classes, 1));

    let seen = ["a", "b", "c", "_Unused", "?"];
    let into = |x: T, attrs: Attrs, version: i64| {
        let nodes = vec![
            node(ENCODER, &["A"], &["S"], attrs),
            number("S", &seen, "Y"),
        ];
        learned_at(
            beside_texts(Spec::new(&[("A", x)], nodes)).out(INT64),
            version,
        )
    };
    let values = || ("values_strings", strs(&["a", "b", "c"]));
    let x = int64(&[2, 2], &[3, -1, 0, 3]);
    let numbers = [("keys_int64s", ints(&[0, 3, 0])), values()];
    add(
        "LabelEncoderSpelled",
        into(x, &numbers, 4).exact(|_, _| Values {
            dims: vec![2, 2],
            data: Elements::Int(vec![1, 3, 2, 1]),
        }),
    );
    let reached = floats(&[4], &[0.5, f64::NAN, 1.0, 2.0]);
    let keyed = [
        ("keys_floats", reals(&[f64::NAN, 1.0, 0.5])),
        values(),
        ("default_string", s("?")),
    ];
    add("LabelEncoderSpelledFloat", into(reached, &keyed, 4));
    let spelled = [("classes_strings", strs(&["b", "a"]))];
    let places = int64(&[4], &[0, 1, 2, -1]);
    add("LabelEncoderClassesSpelled", into(places, &spelled, 1));
    let respelled = |attrs: Attrs| {
        let nodes = vec![
            node(ENCODER, &["S0"], &["T"], attrs),
            number("T", &seen, "Y"),
        ];
        learned_at(over(&[(&[5], &words)], nodes), 4)
    };
    let both = [keys(), ("values_strings", strs(&["a", "b", "c"]))];
    add("LabelEncoderRespelled", respelled(&both));
    // Each list as a tensor, which `ai.onnx.ml` 4 adds.
    let listed = [
        ("keys_tensor", text_tensor("K", &[3], &["cat", "鳥", "dog"])),
        ("values_tensor", text_tensor("V", &[3], &["a", "b", "c"])),
        ("default_tensor", text_tensor("D", &[1], &["?"])),
    ];
    add("LabelEncoderTextTensors", respelled(&listed));

    let one_hot = |attrs: Attrs, fed: &[&str]| {
        let nodes = vec![node("ai.onnx.ml.OneHotEncoder", &["S0"], &["Y"], attrs)];
        let count = i64::try_from(fed.len()).unwrap();
        over(&[(&[count], fed)], nodes).out(FLOAT)
    };
    let listed = [("cats_strings", strs(&["dog", "", "cat"])), ("zeros", i(0))];
    add("OneHotEncoderTexts", one_hot(&listed[..1], &words));
    add(
        "OneHotEncoderTextsStrict",
        one_hot(&listed, &["cat", "dog", "cat", ""]),
    );

    let x = floats(&[4, 2], &[1.0, 0.0, 0.0, 1.0, -1.0, -1.0, 2.0, 1.0]);
    let linear = [
        ("coefficients", reals(&[1.0, 0.0, 0.0, 1.0, -1.0, -1.0])),
        ("intercepts", reals(&[0.0; 3])),
        ("classlabels_strings", strs(&["c", "a", "b"])),
    ];
    let nodes = vec![
        node("ai.onnx.ml.LinearClassifier", &["A"], &["L", "Z"], &linear),
        number("L", &["a", "b", "c"], "Y"),
    ];
    let case = beside_texts(Spec::new(&[("A", x)], nodes));
    add("LinearClassifierTexts", case.out(INT64));
}

fn joins(add: &mut impl FnMut(&str, Spec)) {
    let joined = |a: (&[i64], &[&str]), b: (&[i64], &[&str]), seen: &[&str]| {
        over(
            &[a, b],
            vec![
                node("StringConcat", &["S0", "S1"], &["T"], &[]),
                number("T", seen, "Y"),
            ],
        )
    };
    add(
        "StringConcat",
        joined(
            (&[2], &["abc", "def"]),
            (&[2], &[".com", ".net"]),
            &["abc.com", "def.net"],
        ),
    );
    add(
        "StringConcatScalar",
        joined((&[], &["cat"]), (&[], &["s"]), &["cats"]),
    );
    add(
        "StringConcatEmpty",
        joined(
            (&[3], &["abc", "", ""]),
            (&[3], &["", "的", ""]),
            &["", "abc", "的"],
        ),
    );
    add(
        "StringConcatRows",
        joined(
            (&[2, 1], &["a", "b"]),
            (&[3], &["x", "y", "z"]),
            &["ax", "ay", "az", "bx", "by", "bz"],
        ),
    );
    add(
        "StringConcatStretched",
        joined(
            (&[1], &["a"]),
            (&[2, 2], &["x", "y", "z", ""]),
            &["a", "ax", "ay", "az"],
        ),
    );
}

fn matches(add: &mut impl FnMut(&str, Spec)) {
    let mut held = |name: &str, pattern: &str, texts: &[&str]| {
        let count = i64::try_from(texts.len()).unwrap();
        let nodes = vec![
            node(
                "RegexFullMatch",
                &["S0"],
                &["B"],
                &[("pattern", s(pattern))],
            ),
            node("Cast", &["B"], &["Y"], &[to(INT64)]),
        ];
        add(name, over(&[(&[count], texts)], nodes));
    };
    held(
        "RegexFullMatch",
        r"www\.[\w.-]+\.\bcom\b",
        &[
            "www.google.com",
            "www.facebook.com",
            "www.bbc.co.uk",
            "www.a.comx",
        ],
    );
    held(
        "RegexFullMatchAlternatives",
        "a|ab",
        &["a", "ab", "abc", "b", ""],
    );
    held("RegexFullMatchEmpty", "", &["", "a"]);
    held("RegexFullMatchLazy", "a+?", &["a", "aaa", "ba"]);
    held(
        "RegexFullMatchFolded",
        "(?i)straSSe[a-c]",
        &["STRASSEB", "strassea", "strasse"],
    );
    held(
        "RegexFullMatchFoldedSets",
        r"(?i)[^\W_]+-\p{Lu}+\ \P{Lu}+",
        &["tasK-abc 12", "ta_k-abc 1", "k-a a"],
    );
    held("RegexFullMatchDot", "a.b", &["a\nb", "a b", "a鳥b", "a\rb"]);
    held("RegexFullMatchDotAll", "(?s)a.b", &["a\nb", "ab"]);
    held("RegexFullMatchLines", "(?m)^a$\n^b$", &["a\nb", "a\nbc"]);
    held("RegexFullMatchEnd", "a$", &["a", "a\n"]);
    held(
        "RegexFullMatchClass",
        r"[[:alpha:]_]+[^\d[:space:]]\d{2,3}",
        &["ab-12", "ab 12", "a_x1234", "é-12"],
    );
    held("RegexFullMatchBracket", r"[]a^-]+", &["]a-^", "b", "a"]);
    held(
        "RegexFullMatchLetters",
        r"\pL+\p{Greek}\PL",
        &["éδ1", "eδδ", "δ1", "aeδ "],
    );
    held(
        "RegexFullMatchQuoted",
        r"\Qa.b*\E+\x41\x{9ce5}",
        &["a.b*A鳥", "a.b**A鳥", "axb*A鳥"],
    );
    held(
        "RegexFullMatchPerl",
        r"\w\s\W",
        &["é \u{b}", "a -", "a\u{b}-", "a\t-", "a\u{a0}-"],
    );
}

fn normalizers(add: &mut impl FnMut(&str, Spec)) {
    const DAYS: [&str; 4] = ["monday", "tuesday", "wednesday", "thursday"];
    let mut held = |name: &str, dims: &[i64], fed: &[&str], attrs: Attrs, seen: &[&str]| {
        add(name, made("StringNormalizer", dims, fed, attrs, seen));
    };
    let stop = || ("stopwords", strs(&["monday"]));
    let sensitive = || ("is_case_sensitive", i(1));
    let case = |action: &str| ("case_change_action", s(action));
    held(
        "StringNormalizer",
        &[4],
        &DAYS,
        &[sensitive(), stop()],
        &DAYS[1..],
    );
    held(
        "StringNormalizerUpper",
        &[4],
        &DAYS,
        &[case("UPPER"), sensitive(), stop()],
        &["TUESDAY", "WEDNESDAY", "THURSDAY", "MONDAY"],
    );
    let mixed = ["Monday", "Tuesday", "MONDAY", "ÉTÉ", "Tuesday", "monday"];
    held(
        "StringNormalizerRow",
        &[1, 6],
        &mixed,
        &[case("LOWER"), stop()],
        &["monday", "tuesday", "été"],
    );
    held(
        "StringNormalizerSensitive",
        &[6],
        &mixed,
        &[case("LOWER"), sensitive(), stop()],
        &["monday", "tuesday", "été"],
    );
    held(
        "StringNormalizerStopUpper",
        &[3],
        &["été", "ÉTÉ", "b"],
        &[case("NONE"), ("stopwords", strs(&["ÉTÉ"]))],
        &["été", "ÉTÉ", "b"],
    );
    let gone = ["monday", "monday"];
    held(
        "StringNormalizerNone",
        &[2],
        &gone,
        &[sensitive(), stop()],
        &["", "monday"],
    );
    held(
        "StringNormalizerNoneRow",
        &[1, 2],
        &gone,
        &[stop()],
        &["", "monday"],
    );
    held(
        "StringNormalizerUnstopped",
        &[2],
        &["b", "a"],
        &[case("UPPER"), ("locale", s("en_US.UTF-8"))],
        &["A", "B"],
    );
}

fn splits(add: &mut impl FnMut(&str, Spec)) {
    /// The delimiter, and the most splits.
    type Asked<'a> = (Option<&'a str>, Option<i64>);
    let asked = |(delimiter, most): Asked| -> Vec<(&'static str, Attr)> {
        let mut attrs: Vec<(&'static str, Attr)> = Vec::new();
        attrs.extend(delimiter.map(|d| ("delimiter", s(d))));
        attrs.extend(most.map(|m| ("maxsplit", i(m))));
        attrs
    };
    let mut held = |name: &str, dims: &[i64], fed: &[&str], of: Asked, seen: &[&str]| {
        let attrs = asked(of);
        add(name, made("StringSplit", dims, fed, &attrs, seen));
        let count = vec![node("StringSplit", &["S0"], &["T", "Y"], &attrs)];
        add(&format!("{name}Count"), over(&[(dims, fed)], count));
    };
    held(
        "StringSplit",
        &[2],
        &["abc.com", "def.net"],
        (Some("."), None),
        &["abc", "com", "def", "net"],
    );
    held(
        "StringSplitConsecutive",
        &[2],
        &["o-n-n--x-", "o-n----nx"],
        (Some("-"), None),
        &["", "o", "n", "x", "nx"],
    );
    held(
        "StringSplitSpace",
        &[4],
        &[
            "hello world !",
            "  hello   world !",
            " hello world   ! ",
            "   ",
        ],
        (None, None),
        &["", "hello", "world", "!"],
    );
    held(
        "StringSplitMost",
        &[2, 2],
        &["hello world", "def.net", "o n  n x ", "the quick brown fox"],
        (Some(""), Some(2)),
        &[
            "",
            "hello",
            "world",
            "def.net",
            "o",
            "n",
            "n x",
            "n x ",
            "the",
            "quick",
            "brown fox",
        ],
    );
    held(
        "StringSplitMostDelimited",
        &[3],
        &["a--b--c--", "--a", ""],
        (Some("--"), Some(1)),
        &["", "a", "b--c--"],
    );
    held(
        "StringSplitUnsplit",
        &[2],
        &["a b", " c d "],
        (None, Some(0)),
        &["", "a b", " c d ", "c d", "c d "],
    );
    held(
        "StringSplitScalar",
        &[],
        &["a,b"],
        (Some(","), None),
        &["a", "b"],
    );
    held("StringSplitNone", &[0], &[], (None, None), &[""]);
    // A program that reads how long a tensor of strings is, and nothing else.
    let shape = vec![
        node("StringSplit", &["S0"], &["T", "N"], &[]),
        node("Shape", &["T"], &["E"], &[]),
        node("Add", &["E", "A"], &["Y"], &[]),
    ];
    add("StringSplitShape", over(&[(&[2], &["a b", "c"])], shape));
    // "consecutive whitespace characters are regarded as a single separator",
    // where onnxruntime splits at the space alone.
    let letters = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let spaced = "a\tb\n\u{b}c\u{c}d\re\u{a0}f\u{3000}g h";
    let whole = made("StringSplit", &[1], &[spaced], &[], &letters);
    add(
        "StringSplitWhitespace",
        whole.exact(|_, _| Values {
            dims: vec![1, 8],
            data: Elements::Int((0..8).collect()),
        }),
    );
}

/// `Tokenizer`'s attributes, all but the tokens.
fn rows(marks: bool, fewest: i64) -> Vec<(&'static str, Attr)> {
    vec![
        ("mark", i(marks.into())),
        ("mincharnum", i(fewest)),
        ("pad_value", s("#")),
    ]
}

fn separated(add: &mut impl FnMut(&str, Spec)) {
    let mut held = |name: &str,
                    fed: (&[i64], &[&str]),
                    separators: &[&str],
                    rows: Vec<(&'static str, Attr)>,
                    seen: &[&str]| {
        let mut attrs = rows;
        attrs.push(("separators", strs(separators)));
        add(name, made(TOKENIZER, fed.0, fed.1, &attrs, seen));
    };
    let greeting: (&[i64], &[&str]) = (&[2], &["Hello World", "I love computer science !"]);
    let words = [
        "#", "Hello", "World", "I", "love", "computer", "science", "!", "\u{2}", "\u{3}",
    ];
    held("Tokenizer", greeting, &[" "], rows(false, 1), &words);
    held("TokenizerMarks", greeting, &[" "], rows(true, 1), &words);
    held("TokenizerLong", greeting, &[" "], rows(false, 2), &words);
    let rough: (&[i64], &[&str]) = (&[2, 2], &["a, b;;c", ",x ", "", "鳥;y,"]);
    let parts = [
        "#", "", "a", " b", "c", "x ", "鳥", "y", "b", "x", "\u{2}", "\u{3}",
    ];
    held(
        "TokenizerSeveral",
        rough,
        &[",", ";"],
        rows(false, 1),
        &parts,
    );
    held(
        "TokenizerPattern",
        rough,
        &["[,; ]+"],
        rows(true, 1),
        &parts,
    );
    held(
        "TokenizerOverlapping",
        (&[2], &["aabcb", "xaby"]),
        &["ab", "a|b"],
        rows(false, 1),
        &["#", "a", "b", "c", "cb", "x", "y"],
    );
    // The longest match separates, whichever alternative is first.
    held(
        "TokenizerSeparatedLongest",
        (&[2], &["xaby", "aab"]),
        &["a|ab"],
        rows(false, 1),
        &["#", "x", "y", "by", "b"],
    );
    held(
        "TokenizerCharacters",
        (&[2], &["a鳥 ", ""]),
        &[""],
        rows(true, 1),
        &["#", "a", "鳥", " ", "\u{2}", "\u{3}"],
    );
    held(
        "TokenizerNone",
        (&[2], &[" ", ""]),
        &[" "],
        rows(false, 1),
        &["#"],
    );
    held(
        "TokenizerNoneMarked",
        (&[2], &[" ", ""]),
        &[" "],
        rows(true, 1),
        &["#", "\u{2}", "\u{3}"],
    );
}

fn matched(add: &mut impl FnMut(&str, Spec)) {
    let mut held =
        |name: &str, fed: &[&str], token: &str, marks: bool, fewest: i64, seen: &[&str]| {
            let mut attrs = rows(marks, fewest);
            attrs.push(("tokenexp", s(token)));
            let count = i64::try_from(fed.len()).unwrap();
            add(name, made(TOKENIZER, &[count], fed, &attrs, seen));
        };
    held(
        "TokenizerMatches",
        &["ab12 cd", "--x9"],
        "[a-z]+",
        true,
        1,
        &["#", "ab", "cd", "x", "\u{2}", "\u{3}"],
    );
    // "a match should be as long as possible", whichever alternative is first.
    held(
        "TokenizerLongest",
        &["abcab", "aab"],
        "a|ab|abc",
        false,
        1,
        &["#", "a", "ab", "abc"],
    );
    held(
        "TokenizerWords",
        &["ab abc", "abab"],
        r"ab\b|ab?",
        false,
        1,
        &["#", "a", "ab"],
    );
    held(
        "TokenizerMatchesLong",
        &["a bb ccc", "dd e"],
        "[a-z]+",
        false,
        2,
        &["#", "bb", "ccc", "dd"],
    );
    held(
        "TokenizerAny",
        &["a鳥", "b\nc"],
        ".",
        false,
        1,
        &["#", "a", "鳥", "b", "\n", "c"],
    );
    held(
        "TokenizerOptional",
        &["baa", "b"],
        "a*",
        false,
        1,
        &["#", "aa", "a", "b", ""],
    );
}

/// `TfIdfVectorizer` of integers and of strings.
fn vectors(add: &mut impl FnMut(&str, Spec)) {
    /// The mode, the shortest and longest n-gram, and the most items skipped.
    type Asked<'a> = (&'a str, [i64; 2], i64);
    let asked = |(mode, [shortest, longest], skipped): Asked| {
        vec![
            ("mode", s(mode)),
            ("min_gram_length", i(shortest)),
            ("max_gram_length", i(longest)),
            ("max_skip_count", i(skipped)),
        ]
    };
    // Four items, three pairs and a triple, and where a row counts each.
    let pool = || {
        vec![
            ("ngram_counts", ints(&[0, 4, 10])),
            ("ngram_indexes", ints(&[0, 9, 2, 3, 4, 7, 6, 5])),
            (
                "pool_int64s",
                ints(&[2, 3, 5, 4, 5, 6, 7, 8, 6, 7, 3, 7, 3]),
            ),
        ]
    };
    let weights = [0.5, 2.0, 1.5, 0.25, 3.0, 0.75, 1.25, 4.0];
    let rows = || int64(&[2, 8], &[1, 3, 7, 3, 3, 7, 3, 5, 8, 6, 7, 5, 6, 8, 7, 8]);
    let made = |x: T, of: Asked, rest: Vec<(&'static str, Attr)>| {
        let mut attrs = asked(of);
        attrs.extend(rest);
        let nodes = vec![node("TfIdfVectorizer", &["A"], &["Y"], &attrs)];
        Spec::new(&[("A", x)], nodes)
    };
    for (name, of) in [
        ("Items", ("TF", [1, 1], 2)),
        ("Pairs", ("TF", [2, 2], 0)),
        ("PairsSkipped", ("TF", [2, 2], 5)),
        ("Triples", ("TF", [3, 3], 1)),
        ("All", ("TF", [1, 3], 2)),
    ] {
        add(&format!("TfIdfVectorizer{name}"), made(rows(), of, pool()));
    }
    for mode in ["TF", "IDF", "TFIDF"] {
        let mut rest = pool();
        rest.push(("weights", reals(&weights)));
        let case = made(rows(), (mode, [1, 3], 1), rest);
        add(&format!("TfIdfVectorizerWeighted{mode}"), case);
    }
    add(
        "TfIdfVectorizerUnweighted",
        made(rows(), ("IDF", [1, 2], 1), pool()),
    );
    let short = int64(&[2], &[5, 6]);
    add("TfIdfVectorizerRow", made(short, ("TF", [1, 3], 3), pool()));
    // No item of the pool stands alone.
    let paired = vec![
        ("ngram_counts", ints(&[0, 0])),
        ("ngram_indexes", ints(&[1, 0])),
        ("pool_int64s", ints(&[3, 7, 7, 3])),
    ];
    add(
        "TfIdfVectorizerPairsAlone",
        made(rows(), ("TF", [1, 2], 0), paired),
    );
    let mut attrs = asked(("TFIDF", [1, 2], 1));
    attrs.extend([
        ("ngram_counts", ints(&[0, 2])),
        ("ngram_indexes", ints(&[0, 1, 2, 3])),
        ("pool_strings", strs(&["the", "", "the", "cat", "cat", ""])),
        ("weights", reals(&[0.5, 2.0, 1.5, 3.0])),
    ]);
    let words = ["the", "a", "cat", "", "the", "cat", "The", ""];
    let vector = || vec![node("TfIdfVectorizer", &["S0"], &["Y"], &attrs)];
    add(
        "TfIdfVectorizerTexts",
        over(&[(&[2, 4], &words)], vector()).out(FLOAT),
    );
    add(
        "TfIdfVectorizerTextsRow",
        over(&[(&[8], &words)], vector()).out(FLOAT),
    );
}
