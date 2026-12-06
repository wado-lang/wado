mod bundled_asset;
mod const_regions;
mod data_section;
mod grammar_corpus;
mod highlight_corpus;
mod highlight_vocab;
mod pipeline;
mod rust_move;
mod rust_rename;
mod template;
mod wasm_tools;

use lexopt::Arg::{Long, Short, Value};
use wado_compiler::OptLevel;

const COMMANDS: &str = "golden-dump, bundled-asset, const-regions, grammar-corpus, \
     highlight-corpus, highlight-vocab, component-embed, component-new, compose, print, objdump, rust-rename, \
     rust-move";

fn main() {
    let mut parser = lexopt::Parser::from_env();
    let cmd = match parser.next().expect("failed to parse args") {
        Some(Value(v)) => v.to_string_lossy().into_owned(),
        Some(other) => {
            panic!("expected subcommand as first argument, got {other:?} (commands: {COMMANDS})")
        }
        None => panic!("command is required ({COMMANDS})"),
    };
    match cmd.as_str() {
        "golden-dump" => golden_dump(parser),
        "bundled-asset" => bundled_asset::run(parser),
        "const-regions" => const_regions::run(parser),
        "grammar-corpus" => grammar_corpus::run(parser),
        "highlight-corpus" => highlight_corpus::run(parser),
        "highlight-vocab" => highlight_vocab::run(parser),
        "component-embed" => wasm_tools::component_embed(parser),
        "component-new" => wasm_tools::component_new(parser),
        "compose" => wasm_tools::compose(parser),
        "print" => wasm_tools::print(parser),
        "objdump" => wasm_tools::objdump(parser),
        "rust-rename" => rust_rename::run(parser),
        "rust-move" => rust_move::run(parser),
        other => panic!("unknown command: {other}"),
    }
}

fn golden_dump(mut parser: lexopt::Parser) {
    let mut in_template: Option<String> = None;
    let mut emits: Vec<pipeline::Emit> = Vec::new();
    let mut opt_level = OptLevel::O2;
    let mut skip_empty = false;
    let mut default_world: Option<String> = None;

    while let Some(arg) = parser.next().expect("failed to parse args") {
        match arg {
            Long("in") => {
                in_template = Some(parser.value().unwrap().to_string_lossy().into_owned());
            }
            // One output per `--emit <phase>:<out-template>`. A single invocation
            // can render every phase for each fixture, which keeps the golden set
            // consistent and lets the tool prune stale files itself.
            Long("emit") => {
                let val = parser.value().unwrap().to_string_lossy().into_owned();
                let (phase_str, out_template) = match val.split_once(':') {
                    Some(parts) => parts,
                    None => panic!("--emit expects <phase>:<out-template>, got {val:?}"),
                };
                emits.push(pipeline::Emit {
                    phase: parse_phase(phase_str),
                    out_template: out_template.to_string(),
                });
            }
            Short('O') => {
                let val = parser.value().unwrap().to_string_lossy().into_owned();
                opt_level = match val.as_str() {
                    "0" => OptLevel::O0,
                    "1" => OptLevel::O1,
                    "2" => OptLevel::O2,
                    "3" => OptLevel::O3,
                    "s" => OptLevel::Os,
                    _ => panic!("unknown optimization level: -O{val}"),
                };
            }
            Long("skip-empty") => {
                skip_empty = true;
            }
            // World for fixtures with no `__DATA__` section at all. The
            // `tests/fixtures` e2e set passes `test` (library-shaped sources run
            // under the test world); the format set omits it to keep the CLI
            // default.
            Long("default-world") => {
                default_world = Some(parser.value().unwrap().to_string_lossy().into_owned());
            }
            _ => panic!("unexpected argument: {arg:?}"),
        }
    }

    let in_template = in_template.expect("--in is required");
    assert!(
        !emits.is_empty(),
        "at least one --emit <phase>:<out-template> is required"
    );
    pipeline::run_pipeline(
        &in_template,
        &emits,
        opt_level,
        skip_empty,
        default_world.as_deref(),
    );
}

fn parse_phase(val: &str) -> pipeline::Phase {
    match val {
        "wir" => pipeline::Phase::Wir,
        "nir" => pipeline::Phase::Nir,
        "nir-lowered" => pipeline::Phase::NirLowered,
        "wat" => pipeline::Phase::Wat,
        _ => panic!("unknown phase: {val} (expected wir, nir, nir-lowered, or wat)"),
    }
}
