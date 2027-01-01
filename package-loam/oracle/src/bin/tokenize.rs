//! Writes an example's tokenize.json: the ids Hugging Face's tokenizer gives
//! each of a set of texts, which the Tokenizer Loam generates must give too.
//!
//!   mise run loam-oracle-tokenize <example>

use loam_oracle::greedy::example;
use loam_oracle::tokenized;

fn main() {
    let name = std::env::args().nth(1).expect("usage: tokenize <example>");
    let dir = example(&name);
    // `specials` says whether the tokenizer adds its special tokens, as
    // Gemma's `<bos>` first.
    let (tokenizer, specials, texts): (_, _, &[&str]) = match name.as_str() {
        "gemma3-270m" => (
            dir.join("build/tokenizer.json"),
            true,
            &[
                "Hello, my name is",
                "It's what they've said: we'll see, I'd guess.",
                "  two leading spaces, and three   inside",
                "trailing spaces   ",
                "tab\there\nnewline\n\nblank line",
                "digits 12345 and 3.14 and x2",
                "punctuation!!! ...?? (braces) [brackets] {curly} <angle> #hash @at",
                "café naïve Ωmega",
                "日本語のテキスト",
                "emoji 😀👍🏽 done",
                "rare 𝔘𝔫𝔦𝔠𝔬𝔡𝔢 and \u{1} control",
                "<start_of_turn>user\nWhat is the capital of France?<end_of_turn>\n<start_of_turn>model\n",
            ],
        ),
        // It adds no `<bos>`, which the text spells.
        "gemma4-e2b" => (
            dir.join("build/tokenizer.json"),
            true,
            &[
                "<bos>Hello, my name is",
                "  two leading spaces, and three   inside",
                "trailing spaces   ",
                "tab\there\nnewline\n\nblank line",
                "digits 12345 and 3.14 and x2",
                "punctuation!!! ...?? (braces) [brackets] {curly} <angle> #hash @at",
                "日本語のテキスト",
                "emoji 😀👍🏽 done",
                "rare 𝔘𝔫𝔦𝔠𝔬𝔡𝔢 and \u{1} control",
                "<bos><|turn>user\nWhat is the capital of France?<turn|>\n<|turn>model\n",
            ],
        ),
        "gpt-oss-20b" => (
            dir.join("build/tokenizer.json"),
            false,
            &[
                "Hello, my name is",
                "It's what they've said: we'll see, I'd guess, you're right, I'm here.",
                "DON'T SHOUT'S, They'Re MiXeD",
                "parseHTMLString camelCase XMLHttpRequest",
                "  two leading spaces, and three   inside",
                "trailing spaces   ",
                "tab\there\nnewline\n\nblank line\r\n\r\nwindows",
                " \n mixed \t\n whitespace",
                "digits 12345 and 3.14 and x2 and 1234567",
                "punctuation!!! ...?? (braces) [brackets] {curly} <angle> #hash @at",
                "fn main() {\n    let x = a/b;\n}\n// path/to/file\n",
                "café naïve Ωmega ǅungla",
                "日本語のテキスト、カタカナ。",
                "emoji 😀👍🏽 done",
                "combining é and ́alone",
                "rare 𝔘𝔫𝔦𝔠𝔬𝔡𝔢 and \u{1} control",
                "<|start|>user<|message|>What is 2+2?<|end|><|start|>assistant",
            ],
        ),
        "gpt2-124m" => (
            dir.join("tokenizer.json"),
            false,
            &[
                "Hello, my name is",
                "Hello world",
                "It's what they've said: we'll see, I'd guess, you're right, I'm here.",
                "Don't SHOUT'S",
                "  two leading spaces, and three   inside",
                "trailing spaces   ",
                "tab\there\nnewline\n\nblank line",
                " \n mixed \t\n whitespace",
                "digits 12345 and 3.14 and x2",
                "punctuation!!! ...?? (braces) [brackets] {curly} <angle> #hash @at",
                "café naïve Ωmega",
                "日本語のテキスト",
                "emoji 😀👍🏽 done",
                "end<|endoftext|>start",
            ],
        ),
        other => panic!("no tokenizer oracle for the example {other}"),
    };
    let tokenize = tokenized(&tokenizer, specials, texts);
    println!("{} texts", tokenize.tokenize.len());
    loam_oracle::write_json(&dir.join("tokenize.json"), &tokenize);
}
