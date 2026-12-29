//! A compile emits the same bytes whether it elaborates a stdlib module itself
//! or takes it from the snapshot an earlier compile on its thread left.
//!
//! One program and one level to a test: each needs a thread that has compiled
//! nothing yet.

use std::path::Path;

use crate::common::compile_source_with_compiler_options;
use wado_compiler::{CompilerOptions, OptLevel};

const COLLECTIONS: &str = r#"
use { println, Stdout } from "core:cli";
use { TreeMap } from "core:collections";
struct Pair<A, B> { left: A, right: B }
fn show(p: Pair<String, u8>) -> String { return `${p.left}=${p.right}`; }
export fn run() with Stdout {
    println(show({ left: "k", right: 200 }));
    let m: TreeMap<String, i32> = { a: 1, b: 2 };
    println(`${m["b"]}`);
}
"#;

const JSON: &str = r#"
use { from_string, to_string } from "core:json";
struct Point { x: i32, y: [i32, String] }
export fn run() {
    let text = to_string(&Point { x: 1, y: [2, "z"] }).unwrap();
    assert from_string::<Point>(text).unwrap().y.1 == "z";
}
"#;

/// Compile `source` three times in a row: with no snapshot of the stdlib
/// modules it imports, with the one the second compile builds, and with that
/// one reused.
fn assert_unmoved_by_snapshots(source: &str, opt_level: OptLevel) {
    let emitted = || {
        let options = CompilerOptions {
            opt_level,
            ..Default::default()
        };
        compile_source_with_compiler_options(Path::new("program.wado"), source, options)
            .expect("the program compiles")
            .wasm
    };
    let first = emitted();
    for _ in 0..2 {
        assert!(emitted() == first, "the output differs on a snapshot");
    }
}

#[test]
fn collections_at_o0() {
    assert_unmoved_by_snapshots(COLLECTIONS, OptLevel::O0);
}

#[test]
fn collections_at_o2() {
    assert_unmoved_by_snapshots(COLLECTIONS, OptLevel::O2);
}

#[test]
fn json_at_o0() {
    assert_unmoved_by_snapshots(JSON, OptLevel::O0);
}

#[test]
fn json_at_o2() {
    assert_unmoved_by_snapshots(JSON, OptLevel::O2);
}
