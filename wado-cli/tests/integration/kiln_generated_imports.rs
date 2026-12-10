//! What generated code imports is walked as hand-written code is: a module it
//! reaches has its clauses run, a clause it writes generates, and each round
//! of generation is walked until one finds nothing new to run.

use predicates::prelude::*;
use std::fs;
use std::path::Path;

use crate::common::{wado_in, write_app, write_library, write_package};

/// A generator package `acme:{name}` in `dir` answering `files`, a list of
/// `OutputFile` literals that may read `header`.
fn write_generator(dir: &Path, name: &str, files: &str) {
    write_package(
        dir,
        name,
        "\n[world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n",
        "generator.wado",
        &format!(
            r#"use {{ Request, Response, OutputFile, Error }} from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> {{
    let header = req.origin().header();
    return Result::Ok(Response {{ files: [{files}] }});
}}
"#
        ),
    );
}

/// An output file `path` whose text after the header is `body`.
fn output(path: &str, body: &str, is_entry: bool) -> String {
    format!(
        r#"OutputFile {{ path: "{path}", content: `${{header}}{body}`, is_entry: {is_entry} }}"#
    )
}

/// `acme:inner`, whose output defines `word()`.
fn write_inner(root: &Path) {
    write_generator(
        &root.join("inner"),
        "inner",
        &output(
            "word.wado",
            r#"pub fn word() -> String { return \"from a clause generated code reached\"; }"#,
            true,
        ),
    );
}

fn run_prints(app: &Path, args: &[&str], expected: &str) {
    wado_in(app)
        .args(args)
        .assert()
        .success()
        .stdout(predicate::str::contains(expected));
}

const MAIN: &str = r#"use { println, Stdout } from "core:cli";
use { greeting } from "./schema.idl" with { generator: { module: "lib:outer" } };

export fn run() with Stdout {
    println(greeting());
}
"#;

#[test]
fn a_dependency_only_generated_code_imports_runs_its_own_clause() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_inner(root);
    write_generator(
        &root.join("outer"),
        "outer",
        &output(
            "greeting.wado",
            r#"use { leaf } from \"lib:leaf\";\npub fn greeting() -> String { return leaf(); }"#,
            true,
        ),
    );
    let leaf = root.join("leaf");
    write_library(
        &leaf,
        "leaf",
        r#"use { word } from "./word.idl" with { generator: { module: "lib:inner" } };

pub fn leaf() -> String {
    return word();
}
"#,
    );
    fs::write(
        leaf.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"leaf\"\nversion = \"0.1.0\"\n\
         lib = \"src/lib.wado\"\n\n[build-dependencies]\n\"lib:inner\" = { path = \"../inner\" }\n",
    )
    .unwrap();
    fs::write(leaf.join("src/word.idl"), "anything\n").unwrap();

    let app = root.join("app");
    write_app(
        &app,
        "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [dependencies]\n\"lib:leaf\" = { path = \"../leaf\" }\n\n\
         [build-dependencies]\n\"lib:outer\" = { path = \"../outer\" }\n",
        MAIN,
    );
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();

    run_prints(
        &app,
        &["run", "src/main.wado"],
        "from a clause generated code reached",
    );
}

/// `acme:outer`, whose entry output generates `word()` from an input it
/// writes beside itself.
fn write_nesting_outer(root: &Path) {
    let files = [
        output(
            "greeting.wado",
            r#"use { word } from \"./word.idl\" with { generator: { module: \"lib:inner\" } };\npub fn greeting() -> String { return word(); }"#,
            true,
        ),
        output("word.idl", "anything", false),
    ]
    .join(", ");
    write_generator(&root.join("outer"), "outer", &files);
}

fn write_nesting_app(root: &Path) -> std::path::PathBuf {
    write_inner(root);
    write_nesting_outer(root);
    let app = root.join("app");
    write_app(
        &app,
        "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [build-dependencies]\n\"lib:outer\" = { path = \"../outer\" }\n\
         \"lib:inner\" = { path = \"../inner\" }\n",
        MAIN,
    );
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    app
}

#[test]
fn a_clause_generated_code_writes_generates() {
    let tmp = tempfile::tempdir().unwrap();
    let app = write_nesting_app(tmp.path());
    run_prints(
        &app,
        &["run", "src/main.wado"],
        "from a clause generated code reached",
    );
}

#[test]
fn generation_stops_at_the_round_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let app = write_nesting_app(tmp.path());
    wado_in(&app)
        .args(["run", "--max-generator-rounds", "1", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--max-generator-rounds"))
        .stderr(predicate::str::contains("word.idl"));
}

#[test]
fn a_generator_that_writes_no_entry_runs_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_generator(
        &root.join("outer"),
        "outer",
        &output("notes.txt", "anything", false),
    );
    let app = root.join("app");
    write_app(
        &app,
        "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [build-dependencies]\n\"lib:outer\" = { path = \"../outer\" }\n",
        MAIN,
    );
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no generated module"))
        .stderr(predicate::str::contains("--max-generator-rounds").not());
}

#[test]
fn a_generator_whose_output_always_writes_a_new_clause_is_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // Each output asks for one more round, on an input of its own output.
    let files = [
        output(
            "greeting.wado",
            r#"use { greeting as deeper } from \"./next.idl\" with { generator: { module: \"lib:outer\" } };\npub fn greeting() -> String { return deeper(); }"#,
            true,
        ),
        output("next.idl", "anything", false),
    ]
    .join(", ");
    write_generator(&root.join("outer"), "outer", &files);
    let app = root.join("app");
    write_app(
        &app,
        "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [build-dependencies]\n\"lib:outer\" = { path = \"../outer\" }\n",
        MAIN,
    );
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--max-generator-rounds"));
}
