//! Writes an example's generate.json, as [`loam_oracle::greedy::write_generated`]
//! says, and for Gemma 3 one more per export. Naming some of the files writes
//! only those.
//!
//!     mise run loam-oracle-generate <example> [generate_q4.json]...

use loam_oracle::greedy::{Generate, write_generated};
use loam_oracle::onnxruntime;

fn outputs(example: &str) -> Vec<Generate<'_>> {
    let generate = |prompts, ends, export, name, logits, webgpu| Generate {
        example,
        prompts,
        ends,
        export,
        name,
        logits,
        webgpu,
    };
    match example {
        "gemma3-270m" => {
            let prompts: &[&str] = &[
                "Hello, my name is",
                "<start_of_turn>user\nWhat is the capital of France?<end_of_turn>\n<start_of_turn>model\n",
            ];
            // `<eos>` and `<end_of_turn>`, generation_config.json's `eos_token_id`.
            let ends: &[i64] = &[1, 106];
            vec![
                generate(prompts, ends, Some("model"), "generate.json", None, true),
                generate(
                    prompts,
                    ends,
                    Some("model_fp16"),
                    "generate_fp16.json",
                    Some("build/logits_fp16.bin"),
                    true,
                ),
                generate(
                    prompts,
                    ends,
                    Some("model_q4"),
                    "generate_q4.json",
                    Some("build/logits_q4.bin"),
                    true,
                ),
                generate(
                    prompts,
                    ends,
                    Some("model_q4f16"),
                    "generate_q4f16.json",
                    Some("build/logits_q4f16.bin"),
                    true,
                ),
            ]
        }
        "gemma4-e2b" => vec![generate(
            &[
                "<bos>Hello, my name is",
                "<bos><|turn>user\nWhat is the capital of France?<turn|>\n<|turn>model\n",
            ],
            // generation_config.json's `eos_token_id`.
            &[1, 106, 50],
            None,
            "generate.json",
            None,
            true,
        )],
        // Its weights outgrow an 8 GB device, so onnxruntime runs it on the CPU alone.
        "gpt-oss-20b" => vec![generate(
            &[
                "Hello, my name is",
                "<|start|>user<|message|>What is 2+2?<|end|><|start|>assistant",
            ],
            // `<|return|>` and `<|endoftext|>`, generation_config.json's `eos_token_id`.
            &[200_002, 199_999],
            None,
            "generate.json",
            Some("build/logits.bin"),
            false,
        )],
        "gpt2-124m" => vec![generate(
            &["Hello, my name is"],
            &[],
            None,
            "generate.json",
            None,
            true,
        )],
        "qwen3.5-0.8b" => vec![generate(
            &[
                "Hello, my name is",
                "<|im_start|>user\nWhat is the capital of France?<|im_end|>\n<|im_start|>assistant\n",
            ],
            // generation_config.json's `eos_token_id`.
            &[248_046, 248_044],
            None,
            "generate.json",
            None,
            false,
        )],
        other => panic!("no oracle for the example {other}"),
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let example = args.next().expect("usage: generate <example> [file]...");
    let named: Vec<String> = args.collect();
    let environment = onnxruntime();
    for output in outputs(&example) {
        if named.is_empty() || named.iter().any(|n| n == output.name) {
            write_generated(&environment, &output);
        }
    }
}
