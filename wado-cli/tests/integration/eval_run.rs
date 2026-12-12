//! `wado run` links `core:eval`, so a program using it runs without the
//! `unportable_import` warning that `wado compile` gives it. The linker is the
//! CLI's, which no fixture reaches, and a fixture cannot lay out the second
//! package a dependency needs.

use std::fs;

use predicates::prelude::*;
use predicates::str::contains;

use crate::common::wado_in;

const PROGRAM: &str = r#"use { println, Stdout } from "core:cli";
use { eval, EvalHost } from "core:eval";

export fn run() with (Stdout, EvalHost) {
    let out = eval(`use { println, Stdout } from "core:cli";
export fn run() with Stdout { println("inner"); }`).unwrap();
    println(`outer saw: ${out.stdout}`);
}
"#;

#[test]
fn wado_run_evaluates_without_the_warning() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("main.wado"), PROGRAM).unwrap();
    wado_in(tmp.path())
        .args(["run", "main.wado"])
        .assert()
        .success()
        .stdout(contains("outer saw: inner"))
        .stderr(contains("unportable_import").not());
}

#[test]
fn wado_compile_warns_on_eval() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("main.wado"), PROGRAM).unwrap();
    wado_in(tmp.path())
        .args(["compile", "main.wado", "-o", "main.wasm"])
        .assert()
        .success()
        .stderr(contains(
            "`core:eval` runs only on the `wado` toolchain host",
        ));
}

/// A dependency that evaluates leaves the component importing `core:eval`, so
/// the warning sits at the `use` of the dependency.
#[test]
fn wado_compile_warns_on_eval_through_a_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    let judge = tmp.path().join("judge");
    fs::create_dir_all(judge.join("src")).unwrap();
    fs::write(
        judge.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"judge\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    fs::write(
        judge.join("src/lib.wado"),
        r#"use { eval } from "core:eval";
pub use { EvalHost } from "core:eval";

pub fn compiles(source: String) -> bool with EvalHost {
    return eval(source).is_ok();
}
"#,
    )
    .unwrap();
    let app = tmp.path().join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\"lib:judge\" = { path = \"../judge\" }\n",
    )
    .unwrap();
    fs::write(
        app.join("main.wado"),
        r#"use { compiles, EvalHost } from "lib:judge";

export fn run() with EvalHost {
    let _ = compiles("export fn run() {}");
}
"#,
    )
    .unwrap();
    wado_in(&app)
        .args(["compile", "main.wado", "-o", "main.wasm"])
        .assert()
        .success()
        .stderr(contains(
            "main.wado:1:33: warning: `lib:judge` reaches `core:eval`, which runs only on",
        ));
}
