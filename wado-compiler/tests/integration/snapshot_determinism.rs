//! A compile emits the same bytes whether it elaborates a stdlib module itself
//! or takes it from the snapshot an earlier compile on its thread left.
//!
//! One program and one level to a test: each needs a thread that has compiled
//! nothing yet.

use std::fs;
use std::path::Path;
use std::thread;

use crate::common::{compile_in_package, compile_source_with_compiler_options};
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

/// Instances of a generic variant that a snapshot met in another order.
const VARIANTS: &str = r#"
use { from_string, to_string } from "core:json";
use { TreeMap } from "core:collections";
struct Row {
    a: Option<char>,
    b: Option<String>,
    c: Option<i32>,
    d: Option<bool>,
    e: Option<f64>,
    f: Result<String, i32>,
    g: Result<i32, String>,
    h: Option<List<String>>,
}
fn row(n: i32) -> Row {
    return Row {
        a: Some('a'), b: null, c: Some(n), d: Some(true), e: null,
        f: Err(n), g: Ok(n), h: Some(["h"]),
    };
}
export fn run() {
    assert row(1) < row(2);
    assert `${row(1):?}` != `${row(2):?}`;
    assert from_string::<Option<i32>>("3").unwrap() == Some(3);
    assert to_string(&Option::Some(true)).unwrap() == "true";
    let m: TreeMap<String, Option<bool>> = { a: Some(true) };
    assert m["a"] == Some(true);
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

#[test]
fn variants_at_o0() {
    assert_unmoved_by_snapshots(VARIANTS, OptLevel::O0);
}

#[test]
fn variants_at_o2() {
    assert_unmoved_by_snapshots(VARIANTS, OptLevel::O2);
}

fn write_file(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The manifest of an application whose `lib:dep` is at `dependency`.
fn manifest(dependency: &str) -> String {
    format!(
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\"lib:dep\" = {{ path = \"{dependency}\" }}\n"
    )
}

fn emitted_in_package(path: &Path, source: &str) -> Vec<u8> {
    compile_in_package(path, source, CompilerOptions::default())
        .expect("the program compiles")
        .wasm
}

/// A file a dependency includes is read again by each compile, though the
/// module including it keeps its parse.
#[test]
fn an_edited_include_of_a_dependency_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| write_file(dir.path(), path, text);
    write(
        "greet/wado.toml",
        "[package]\nnamespace = \"acme\"\nname = \"greet\"\nversion = \"0.1.0\"\nlib = \"lib.wado\"\n",
    );
    write(
        "greet/lib.wado",
        "pub fn hello() -> String { return #include_str(\"./hello.txt\"); }\n",
    );
    write("app/wado.toml", &manifest("../greet"));
    let source = r#"
use { println, Stdout } from "core:cli";
use { hello } from "lib:dep";
export fn run() with Stdout { println(hello()); }
"#;
    let emitted = || emitted_in_package(&dir.path().join("app/main.wado"), source);
    write("greet/hello.txt", "the first text");
    let first = emitted();
    for _ in 0..2 {
        assert!(emitted() == first, "the output differs on a snapshot");
    }
    write("greet/hello.txt", "the other text");
    for _ in 0..3 {
        assert!(emitted() != first, "the edited file is not read");
    }
}

/// Two packages may depend on one file under different names, which the output
/// spells.
#[test]
fn a_dependency_another_package_names_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| write_file(dir.path(), path, text);
    write("tool.txt", "the included text");
    write(
        "tool.wado",
        "pub struct Tool { x: i32 }\nimpl Tool { pub const TEXT: String = #include_str(\"./tool.txt\"); }\n",
    );
    for (package, tool) in [("a", "../tool.wado"), ("x/b", "../../tool.wado")] {
        write(&format!("{package}/wado.toml"), &manifest(tool));
    }
    let source = r#"
use { println, Stdout } from "core:cli";
use { Tool } from "lib:dep";
export fn run() with Stdout { println(Tool::TEXT); }
"#;
    let emitted = |path: &str| emitted_in_package(&dir.path().join(path), source);
    let cold = thread::scope(|scope| scope.spawn(|| emitted("x/b/main.wado")).join().unwrap());
    // Both reach the file as `../../tool.wado`.
    for _ in 0..2 {
        emitted("a/sub/main.wado");
    }
    assert!(
        emitted("x/b/main.wado") == cold,
        "the output differs on a snapshot"
    );
}

/// A dependency's type derives a method that a trait of the program declares
/// too. The program's impl is written, and the derived one lies in a snapshot
/// or beside it.
#[test]
fn an_ambiguity_lists_its_candidates_alike() {
    let dir = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| write_file(dir.path(), path, text);
    write(
        "dep.wado",
        "pub struct Point { pub x: i32 }\npub fn alike(a: &Point) -> bool { return *a == *a; }\n",
    );
    write("app/wado.toml", &manifest("../dep.wado"));
    let source = r#"
use { Point, alike } from "lib:dep";
trait Alike { fn eq(&self, other: &Self) -> bool; }
impl Alike for Point { fn eq(&self, other: &Self) -> bool { return true; } }
export fn run() {
    let p = Point { x: 1 };
    assert alike(&p) && p.eq(&p);
}
"#;
    let path = dir.path().join("app/main.wado");
    let reported = || match compile_in_package(&path, source, CompilerOptions::default()) {
        Ok(_) => panic!("two traits answer the call"),
        Err(error) => format!("{error:?}"),
    };
    let first = reported();
    assert!(first.contains("'Alike' and 'Eq'"), "{first}");
    for _ in 0..2 {
        assert_eq!(reported(), first);
    }
}
