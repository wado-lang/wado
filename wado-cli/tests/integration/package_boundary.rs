//! A relative path stays in the package of the module writing it, whatever kind
//! of path it is, and a dependency cycle through a table other than
//! `[dependencies]` builds.

use std::fs;
use std::path::Path;

use predicates::prelude::*;

use crate::common::{wado_in, write_app, write_library, write_package};

/// `src/main.wado` of a package `app`, beside a package `other` holding a file
/// of every kind a path may name.
fn check_beside_another_package(main: &str) -> assert_cmd::assert::Assert {
    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join("other");
    write_library(&other, "other", "pub fn o() -> i32 { return 1; }\n");
    fs::write(other.join("src/text.txt"), "text").unwrap();
    fs::write(
        other.join("src/one.wat"),
        "(module (func (export \"one\") (result i32) i32.const 1))",
    )
    .unwrap();
    fs::write(other.join("src/gen.wado"), "").unwrap();
    let app = tmp.path().join("app");
    write_app(&app, "", main);
    fs::write(app.join("src/schema.idl"), "schema").unwrap();
    fs::write(app.join("src/gen.wado"), "").unwrap();
    wado_in(&app).args(["check", "src/main.wado"]).assert()
}

fn assert_outside(main: &str, path: &str) {
    check_beside_another_package(main)
        .failure()
        .stderr(predicate::str::contains(format!(
            "'{path}' lies outside this package"
        )));
}

#[test]
fn a_use_leaving_its_package_is_an_error() {
    assert_outside(
        "use { o } from \"../../other/src/lib.wado\";\nexport fn run() { o(); }\n",
        "../../other/src/lib.wado",
    );
}

#[test]
fn an_included_file_outside_the_package_is_an_error() {
    assert_outside(
        "export fn run() { assert #include_str(\"../../other/src/text.txt\").len() > 0; }\n",
        "../../other/src/text.txt",
    );
}

#[test]
fn a_wasm_asset_outside_the_package_is_an_error() {
    assert_outside(
        "use { one } from \"../../other/src/one.wat\" with { type: \"wat\" };\n\
         export fn run() { one(); }\n",
        "../../other/src/one.wat",
    );
}

#[test]
fn a_kiln_clause_naming_a_path_outside_the_package_is_an_error() {
    for (from, clause, path) in [
        (
            "../../other/src/text.txt",
            "module: \"./gen.wado\"",
            "../../other/src/text.txt",
        ),
        (
            "./schema.idl",
            "module: \"../../other/src/gen.wado\"",
            "../../other/src/gen.wado",
        ),
        (
            "./schema.idl",
            "module: \"./gen.wado\", inputs: [\"../../other/src/text.txt\"]",
            "../../other/src/text.txt",
        ),
        (
            "./schema.idl",
            "module: \"./gen.wado\", output_dir: \"../../other/generated\"",
            "../../other/generated",
        ),
    ] {
        assert_outside(
            &format!(
                "use {{ g }} from \"{from}\" with {{ generator: {{ {clause} }} }};\n\
                 export fn run() {{ g(); }}\n"
            ),
            path,
        );
    }
}

/// A path into a directory that does not exist reports the missing file.
#[test]
fn a_missing_directory_in_the_package_is_not_outside_it() {
    check_beside_another_package(
        "use { m } from \"./missing/m.wado\";\nexport fn run() { m(); }\n",
    )
    .failure()
    .stderr(
        predicate::str::contains("./missing/m.wado")
            .and(predicate::str::contains("lies outside").not()),
    );
}

/// A module in no package has none to leave.
#[test]
fn a_module_in_no_package_names_any_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_library(
        &root.join("other"),
        "other",
        "pub fn o() -> i32 { return 1; }\n",
    );
    fs::write(
        root.join("main.wado"),
        "use { o } from \"./other/src/lib.wado\";\nexport fn run() { o(); }\n",
    )
    .unwrap();
    wado_in(root)
        .args(["check", "main.wado"])
        .assert()
        .success();
}

/// A single-file dependency is a package with no manifest, so a file in no
/// package is its own and another package's is not.
#[test]
fn a_single_file_dependency_does_not_enter_another_package() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_library(
        &root.join("other"),
        "other",
        "pub fn o() -> i32 { return 1; }\n",
    );
    fs::write(
        root.join("beside.wado"),
        "pub fn o() -> i32 { return 1; }\n",
    )
    .unwrap();
    let app = root.join("app");
    write_app(
        &app,
        "[dependencies]\n\"lib:one\" = { path = \"../one.wado\" }\n",
        "use { o } from \"lib:one\";\nexport fn run() { o(); }\n",
    );
    let check_through = |path: &str| {
        fs::write(
            root.join("one.wado"),
            format!("pub use {{ o }} from \"{path}\";\n"),
        )
        .unwrap();
        wado_in(&app).args(["check", "src/main.wado"]).assert()
    };
    check_through("./beside.wado").success();
    check_through("./other/src/lib.wado")
        .failure()
        .stderr(predicate::str::contains(
            "'./other/src/lib.wado' lies outside this package",
        ));
}

/// `base`, whose test uses `built`, which depends on `base`.
fn base_tested_with_what_uses_it(root: &Path) {
    let base = root.join("base");
    write_package(
        &base,
        "base",
        "lib = \"src/lib.wado\"\n\n\
         [dev-dependencies]\n\"acme:built\" = { path = \"../built\" }\n",
        "lib.wado",
        "pub fn one() -> i32 { return 1; }\n",
    );
    fs::create_dir_all(base.join("tests")).unwrap();
    fs::write(
        base.join("tests/lib_test.wado"),
        "use { two } from \"acme:built\";\n\ntest \"two\" { assert two() == 2; }\n",
    )
    .unwrap();
    write_package(
        &root.join("built"),
        "built",
        "lib = \"src/lib.wado\"\n\n\
         [dependencies]\n\"acme:base\" = { path = \"../base\" }\n",
        "lib.wado",
        "use { one } from \"acme:base\";\n\npub fn two() -> i32 { return one() + one(); }\n",
    );
}

#[test]
fn a_cycle_through_a_dev_dependency_builds() {
    let tmp = tempfile::tempdir().unwrap();
    base_tested_with_what_uses_it(tmp.path());
    for package in ["base", "built"] {
        wado_in(&tmp.path().join(package))
            .arg("test")
            .assert()
            .success();
    }
}

/// `tool` generates a module of `app` and depends on `app`'s library.
#[test]
fn a_cycle_through_a_build_dependency_builds() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    write_package(
        &app,
        "app",
        "lib = \"src/lib.wado\"\n\n\
         [build-dependencies]\n\"acme:tool\" = { path = \"../tool\" }\n",
        "lib.wado",
        "pub fn two() -> i32 { return 2; }\n",
    );
    fs::write(app.join("src/schema.idl"), "schema").unwrap();
    fs::write(
        app.join("src/main.wado"),
        "use { answer } from \"./schema.idl\" with { generator: { module: \"acme:tool\" } };\n\n\
         export fn run() { assert answer() == 2; }\n",
    )
    .unwrap();
    write_package(
        &tmp.path().join("tool"),
        "tool",
        "\n[world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n\n\
         [dependencies]\n\"acme:app\" = { path = \"../app\" }\n",
        "generator.wado",
        r#"use { Error, OutputFile, Request, Response } from "core:kiln";
use { two } from "acme:app";

export fn generate(req: Request) -> Result<Response, Error> {
    let files: List<OutputFile> = [
        OutputFile {
            path: "answer.wado",
            content: `${req.origin().header()}pub fn answer() -> i32 { return ${two()}; }\n`,
            is_entry: true,
        },
    ];
    return Result::Ok(Response { files });
}
"#,
    );
    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success();
}
