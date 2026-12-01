//! `wado run` links `core:eval`, so a program using it runs without the
//! `unportable_import` warning that `wado compile` gives it. The linker is the
//! CLI's, which no fixture reaches.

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
