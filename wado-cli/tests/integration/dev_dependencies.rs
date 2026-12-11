//! `[dev-dependencies]`: imported under `wado test`, `wado tool` and the
//! analysis commands, and refused with its reason by a build or a run.

use predicates::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};

use crate::common::{
    cache_registry_component, lock_registry_component, wado_in, write_app, write_library,
    write_package,
};

const DEV_TABLE: &str = "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
                         [dev-dependencies]\n\"lib:probe\" = { path = \"../probe\" }\n";

const PLAIN_MAIN: &str = "use { println, Stdout } from \"core:cli\";\n\n\
                          export fn run() with Stdout {\n    println(\"app\");\n}\n";

/// An app `acme:app` beside a library `acme:probe` it declares as a
/// dev-dependency, whose `src/main.wado` is `main`. Returns the app's root.
fn app_with_dev_dependency(root: &Path, main: &str) -> PathBuf {
    write_library(
        &root.join("probe"),
        "probe",
        "export fn answer() -> i32 {\n    return 42;\n}\n",
    );
    let app = root.join("app");
    write_app(&app, DEV_TABLE, main);
    app
}

#[test]
fn a_test_imports_a_dev_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with_dev_dependency(tmp.path(), PLAIN_MAIN);
    fs::create_dir_all(app.join("tests")).unwrap();
    fs::write(
        app.join("tests/app_test.wado"),
        "use { answer } from \"lib:probe\";\n\ntest {\n    assert answer() == 42;\n}\n",
    )
    .unwrap();

    wado_in(&app)
        .args(["test", "--no-cache"])
        .assert()
        .success();
    wado_in(&app)
        .args(["check", "tests/app_test.wado"])
        .assert()
        .success();
}

#[test]
fn a_program_a_test_evaluates_imports_a_dev_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with_dev_dependency(tmp.path(), PLAIN_MAIN);
    fs::create_dir_all(app.join("tests")).unwrap();
    fs::write(
        app.join("tests/eval_test.wado"),
        r#"use { eval } from "core:eval";

test {
    let out = eval(`use { println, Stdout } from "core:cli";
use { answer } from "lib:probe";
export fn run() with Stdout { println(answer().to_string()); }`).unwrap();
    assert out.stdout == "42\n", out.stdout;
}
"#,
    )
    .unwrap();

    wado_in(&app)
        .args(["test", "--no-cache", "tests/eval_test.wado"])
        .assert()
        .success();
}

#[test]
fn a_tool_file_imports_a_dev_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with_dev_dependency(tmp.path(), PLAIN_MAIN);
    fs::create_dir_all(app.join("tools")).unwrap();
    fs::write(
        app.join("tools/probe.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { answer } from \"lib:probe\";\n\n\
         export fn run() with Stdout {\n    println(`${answer()}`);\n}\n",
    )
    .unwrap();

    wado_in(&app)
        .args(["tool", "tools/probe.wado"])
        .assert()
        .success()
        .stdout("42\n");
    wado_in(&app)
        .args(["tool", "lib:probe"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "'lib:probe' declares no [world].\"wasi:cli/command\" entry",
        ));
}

#[test]
fn a_tool_runs_a_dev_dependency_command_with_its_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(
        &tmp.path().join("echo"),
        "echo",
        "\n[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n",
        "main.wado",
        "use { args, println, Environment, Stdout } from \"core:cli\";\n\n\
         export fn run() with (Environment, Stdout) {\n    for let a of args() {\n        println(a);\n    }\n}\n",
    );
    let app = tmp.path().join("app");
    write_app(
        &app,
        "[dev-dependencies]\n\"acme:echo\" = { path = \"../echo\" }\n\
         \"acme:fmt\" = { path = \"../echo\" }\n",
        PLAIN_MAIN,
    );

    wado_in(&app)
        .args(["tool", "acme:echo", "--", "one", "two"])
        .assert()
        .success()
        .stdout("one\ntwo\n");
    wado_in(&app)
        .args(["tool", "acme:fmt"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "`acme:fmt` names the package `acme:fmt`, but its source declares `acme:echo`",
        ));
    wado_in(&app)
        .args(["tool", "tool:absent"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "'tool:absent' is not declared in [dependencies] or [dev-dependencies]",
        ));
}

/// The manifest says what a key is: a deprecated bare key runs as any other.
#[test]
fn a_tool_runs_a_bare_key() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(
        &tmp.path().join("echo"),
        "echo",
        "\n[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n",
        "main.wado",
        "use { args, println, Environment, Stdout } from \"core:cli\";\n\n\
         export fn run() with (Environment, Stdout) {\n    for let a of args() {\n        println(a);\n    }\n}\n",
    );
    let app = tmp.path().join("app");
    write_app(
        &app,
        "[dev-dependencies]\necho = { path = \"../echo\" }\n",
        PLAIN_MAIN,
    );

    wado_in(&app)
        .args(["tool", "echo", "--", "one"])
        .assert()
        .success()
        .stdout("one\n");
}

/// A tool's command entry outside its package's directory is built for that
/// package, so it imports what the package declares.
#[test]
fn a_tools_entry_outside_its_package_imports_the_packages_dependencies() {
    let tmp = tempfile::tempdir().unwrap();
    write_library(
        &tmp.path().join("probe"),
        "probe",
        "export fn answer() -> i32 {\n    return 42;\n}\n",
    );
    write_package(
        &tmp.path().join("answer"),
        "answer",
        "\n[world]\n\"wasi:cli/command\" = \"../shared/main.wado\"\n\n\
         [dependencies]\n\"lib:probe\" = { path = \"../probe\" }\n",
        "main.wado",
        PLAIN_MAIN,
    );
    fs::create_dir_all(tmp.path().join("shared")).unwrap();
    fs::write(
        tmp.path().join("shared/main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { answer } from \"lib:probe\";\n\n\
         export fn run() with Stdout {\n    println(`${answer()}`);\n}\n",
    )
    .unwrap();
    let app = tmp.path().join("app");
    write_app(
        &app,
        "[dev-dependencies]\n\"acme:answer\" = { path = \"../answer\" }\n",
        PLAIN_MAIN,
    );

    wado_in(&app)
        .args(["tool", "acme:answer"])
        .assert()
        .success()
        .stdout("42\n");
}

/// A single-file dependency has no manifest, as in a build importing it: run as
/// a tool, it reaches neither the dependencies of the package around the file
/// nor, through a program it evaluates, any package's.
#[test]
fn a_single_file_tool_reaches_no_package_around_it() {
    let tmp = tempfile::tempdir().unwrap();
    write_library(
        &tmp.path().join("probe"),
        "probe",
        "export fn answer() -> i32 {\n    return 42;\n}\n",
    );
    let other = tmp.path().join("other");
    write_app(
        &other,
        "[dependencies]\n\"lib:probe\" = { path = \"../probe\" }\n",
        PLAIN_MAIN,
    );
    fs::create_dir_all(other.join("tools")).unwrap();
    fs::write(
        other.join("tools/evaluates.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { eval, EvalHost } from \"core:eval\";\n\n\
         export fn run() with (Stdout, EvalHost) {\n    \
             let reached = eval(`use { answer } from \"lib:probe\";\n\
             export fn run() { answer(); }`).is_ok();\n    \
             println(`${reached}`);\n}\n",
    )
    .unwrap();
    fs::write(
        other.join("tools/imports.wado"),
        "use { answer } from \"lib:probe\";\n\nexport fn run() { answer(); }\n",
    )
    .unwrap();
    let app = tmp.path().join("app");
    write_app(
        &app,
        "[dev-dependencies]\n\
         \"lib:evaluates\" = { path = \"../other/tools/evaluates.wado\" }\n\
         \"lib:imports\" = { path = \"../other/tools/imports.wado\" }\n",
        PLAIN_MAIN,
    );

    wado_in(&app)
        .args(["tool", "lib:evaluates"])
        .assert()
        .success()
        .stdout("false\n");
    wado_in(&app)
        .args(["tool", "lib:imports"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "dependency 'lib:probe' is not declared",
        ));
}

/// A registry package publishes its command world apart from its library, and
/// no build fetches that artifact yet, so `wado tool` refuses a registry key
/// rather than run the library.
#[test]
fn a_tool_refuses_a_registry_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    let library = tmp.path().join("library.wasm");
    fs::write(&library, b"not a command").unwrap();
    let app = tmp.path().join("app");
    write_app(
        &app,
        "[registries]\ndefault = \"oci://ghcr.io\"\n\n\
         [dev-dependencies]\n\"acme:fmt\" = { version = \"^0.1\" }\n",
        PLAIN_MAIN,
    );
    let cache = app.join(".wado");
    cache_registry_component(&cache, "fmt", "0.1.0", &library, "sha256:0123");
    lock_registry_component(&app, "fmt", "0.1.0", "sha256:0123");

    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .args(["tool", "acme:fmt"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "'acme:fmt' is a registry dependency, whose wasi:cli/command `wado tool` cannot fetch yet",
        ));
}

#[test]
fn a_tool_names_a_key_declared_from_the_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    write_app(
        &app,
        "[dev-dependencies]\n\"tool:fmt\" = { workspace = true }\n",
        PLAIN_MAIN,
    );

    wado_in(&app)
        .args(["tool", "tool:fmt"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "'tool:fmt' is declared with `workspace = true` in ",
        ));
}

#[test]
fn a_run_refuses_a_dev_dependency_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with_dev_dependency(
        tmp.path(),
        "use { println, Stdout } from \"core:cli\";\n\
         use { answer } from \"lib:probe\";\n\n\
         export fn run() with Stdout {\n    println(`${answer()}`);\n}\n",
    );

    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("'lib:probe' is a dev-dependency of ").and(
                predicate::str::contains(
                    "app/wado.toml, which a build of what that package ships does not import",
                ),
            ),
        );
}
