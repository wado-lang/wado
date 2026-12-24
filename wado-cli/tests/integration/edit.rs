//! `wado edit`: a preview writes nothing, `--apply` writes the plan, and a
//! rename that would change what the program means is refused.

use std::fs;

use std::path::PathBuf;

use predicates::prelude::*;

use crate::common::{kiln_consumer_fixture, wado_in};

const LIB: &str = "pub fn helper() -> i32 { return 1; }\n";
const MAIN: &str = "use { helper } from \"./lib.wado\";\nfn run() -> i32 { return helper(); }\n";

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("lib.wado"), LIB).unwrap();
    fs::write(dir.path().join("main.wado"), MAIN).unwrap();
    dir
}

/// Write `text` to `name` under `dir`, making its directories.
fn write_under(dir: &tempfile::TempDir, name: &str, text: &str) {
    let path = dir.path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A `wado.toml` for the package `name`, `rest` after its `[package]` table.
fn manifest(name: &str, rest: &str) -> String {
    format!("[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"0.1.0\"\n{rest}")
}

#[test]
fn rename_previews_without_writing() {
    let dir = workspace();
    wado_in(dir.path())
        .args(["edit", "rename", "./lib.wado#helper", "assist"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "lib.wado:1:8: `helper` -> `assist`",
        ))
        .stdout(predicate::str::contains(
            "main.wado:1:7: `helper` -> `assist`",
        ))
        .stdout(predicate::str::contains(
            "main.wado:2:26: `helper` -> `assist`",
        ))
        .stderr(predicate::str::contains("3 edits in 2 files"));
    assert_eq!(
        fs::read_to_string(dir.path().join("lib.wado")).unwrap(),
        LIB
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("main.wado")).unwrap(),
        MAIN
    );
}

#[test]
fn rename_applies_by_position() {
    let dir = workspace();
    wado_in(dir.path())
        .args(["edit", "rename", "lib.wado:1:8", "assist", "--apply"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(dir.path().join("lib.wado")).unwrap(),
        "pub fn assist() -> i32 { return 1; }\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("main.wado")).unwrap(),
        "use { assist } from \"./lib.wado\";\nfn run() -> i32 { return assist(); }\n"
    );
}

#[test]
fn rename_from_a_subdirectory_reaches_the_whole_package() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| write_under(&dir, name, text);
    write("wado.toml", &manifest("reach", ""));
    write("src/lib.wado", LIB);
    write(
        "tests/t.wado",
        "use { helper } from \"../src/lib.wado\";\nfn t() -> i32 { return helper(); }\n",
    );
    wado_in(&dir.path().join("src"))
        .args(["edit", "rename", "./lib.wado#helper", "assist", "--apply"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(dir.path().join("tests/t.wado")).unwrap(),
        "use { assist } from \"../src/lib.wado\";\nfn t() -> i32 { return assist(); }\n"
    );
}

/// A package nested inside is a package of its own, with dependencies the
/// outer one lacks, so a rename leaves it unread.
#[test]
fn rename_leaves_a_nested_package_out() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| write_under(&dir, name, text);
    write("wado.toml", &manifest("outer", ""));
    write("src/lib.wado", LIB);
    write(
        "sub/wado.toml",
        &manifest(
            "sub",
            "\n[dependencies]\n\"lib:dep\" = { path = \"./dep\" }\n",
        ),
    );
    write("sub/dep/wado.toml", &manifest("dep", ""));
    write("sub/dep/src/lib.wado", "pub fn d() -> i32 { return 2; }\n");
    write(
        "sub/src/main.wado",
        "use { d } from \"lib:dep\";\npub fn s() -> i32 { return d(); }\n",
    );
    wado_in(dir.path())
        .args(["edit", "rename", "src/lib.wado:1:8", "assist"])
        .assert()
        .success()
        .stderr(predicate::str::contains("1 edit in 1 file"));
}

/// A `wado` block that names its source takes the edits on the lines it
/// quotes, and one that names none is left and warned of.
#[test]
fn rename_reaches_the_markdown_that_quotes_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| write_under(&dir, name, text);
    write("wado.toml", &manifest("docs", ""));
    write("src/lib.wado", LIB);
    write(
        "tests/readme_test.wado",
        "use { helper } from \"../src/lib.wado\";\ntest {\n    assert helper() == 1;\n}\n",
    );
    write(
        "README.md",
        "# Docs\n\n<!-- {\"source\": \"./tests/readme_test.wado\"} -->\n\n```wado\nassert helper() == 1;\n```\n",
    );
    write("docs/guide.md", "```wado\nlet n = helper();\n```\n");
    wado_in(dir.path())
        .args(["edit", "rename", "src/lib.wado:1:8", "assist", "--apply"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "README.md:6:8: `helper` -> `assist`",
        ))
        .stderr(predicate::str::contains(
            "docs/guide.md:1: a `wado` block that names no source spells `helper`",
        ))
        .stderr(predicate::str::contains("4 edits in 3 files"));
    assert_eq!(
        fs::read_to_string(dir.path().join("README.md")).unwrap(),
        "# Docs\n\n<!-- {\"source\": \"./tests/readme_test.wado\"} -->\n\n```wado\nassert assist() == 1;\n```\n"
    );
    wado_in(dir.path()).args(["test"]).assert().success();
}

/// A Markdown file the rename cannot read stops none of its edits: it is
/// warned of, and left as it is.
#[test]
fn rename_warns_of_markdown_it_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    write_under(&dir, "wado.toml", &manifest("docs", ""));
    write_under(&dir, "src/lib.wado", LIB);
    fs::create_dir_all(dir.path().join("docs")).unwrap();
    // Latin-1, not UTF-8.
    fs::write(dir.path().join("docs/notes.md"), b"caf\xe9\n").unwrap();
    wado_in(dir.path())
        .args(["edit", "rename", "src/lib.wado:1:8", "assist", "--apply"])
        .assert()
        .success()
        .stderr(predicate::str::contains("warning: ./docs/notes.md: "))
        .stderr(predicate::str::contains(
            "so its `wado` blocks are left as they are",
        ));
    assert_eq!(
        fs::read(dir.path().join("docs/notes.md")).unwrap(),
        b"caf\xe9\n"
    );
}

#[test]
fn rename_refuses_a_capture() {
    let dir = tempfile::tempdir().unwrap();
    let src = "fn f() -> i32 {\n    let a = 1;\n    let b = 2;\n    return a + b;\n}\n";
    fs::write(dir.path().join("a.wado"), src).unwrap();
    wado_in(dir.path())
        .args(["edit", "rename", "a.wado:2:9", "b", "--apply"])
        .assert()
        .failure();
    assert_eq!(fs::read_to_string(dir.path().join("a.wado")).unwrap(), src);
}

#[test]
fn rename_warns_of_a_wire_name_and_keeps_it_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let src = "struct P {\n    x: i32,\n}\n";
    fs::write(dir.path().join("a.wado"), src).unwrap();
    wado_in(dir.path())
        .args(["edit", "rename", "a.wado:2:5", "xx"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "warning: `P::x` serializes as `xx`, not `x`",
        ))
        .stderr(predicate::str::contains("--keep-wire-name"));
    wado_in(dir.path())
        .args([
            "edit",
            "rename",
            "a.wado:2:5",
            "xx",
            "--keep-wire-name",
            "--apply",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("serializes").not());
    assert_eq!(
        fs::read_to_string(dir.path().join("a.wado")).unwrap(),
        "struct P {\n    #[wire(name = \"x\")]\n    xx: i32,\n}\n"
    );
}

/// The modules that import generated code are searched too, whether or not a
/// build ran before and whichever module the clause is in.
#[test]
fn rename_reaches_the_modules_that_import_generated_code() {
    let dir = tempfile::tempdir().unwrap();
    let app = kiln_consumer_fixture(dir.path());
    let write = |name: &str, text: &str| write_under(&dir, &format!("app/{name}"), text);
    write("src/lib.wado", LIB);
    write(
        "src/uses.wado",
        "use { helper } from \"./lib.wado\";\nuse { greeting } from \"./schema.idl\" with {\n    generator: { module: \"lib:gen\" },\n};\npub fn both() -> String { return `${greeting()}${helper()}`; }\n",
    );
    write(
        "tests/t.wado",
        "use { both } from \"../src/uses.wado\";\nfn t() -> String { return both(); }\n",
    );
    wado_in(&app)
        .args(["edit", "rename", "./src/lib.wado#helper", "assist"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "src/uses.wado:5:50: `helper` -> `assist`",
        ));
    wado_in(&app)
        .args(["query", "references", "--symbol", "./src/uses.wado#both"])
        .assert()
        .success()
        .stdout(predicate::str::contains("tests/t.wado:2:27"))
        .stderr(predicate::str::contains("left out").not());
}

/// [`kiln_consumer_fixture`] with [`LIB`] and a user of it whose generator
/// writes `src/generated/greeting.wado`.
fn generating_beside_the_source(dir: &tempfile::TempDir) -> PathBuf {
    let app = kiln_consumer_fixture(dir.path());
    write_under(dir, "app/src/lib.wado", LIB);
    write_under(dir, "app/src/greeting.idl", "anything\n");
    write_under(
        dir,
        "app/src/uses.wado",
        "use { greeting } from \"./greeting.idl\" with {\n    generator: { module: \"lib:gen\", output_dir: \"./generated\" },\n};\nuse { helper } from \"./lib.wado\";\npub fn both() -> String { return `${greeting()}${helper()}`; }\n",
    );
    app
}

/// A module whose generator cannot run costs the answer that module alone,
/// whether its clause or its package's manifest is at fault.
#[test]
fn a_module_that_generates_nothing_leaves_the_others_searched() {
    let dir = tempfile::tempdir().unwrap();
    let app = generating_beside_the_source(&dir);
    let write = |name: &str, text: &str| write_under(&dir, name, text);
    write(
        "app/src/broken.wado",
        "use { greeting } from \"./missing.idl\" with {\n    generator: { module: \"lib:gen\" },\n};\npub fn b() -> String { return greeting(); }\n",
    );
    write("app/nested/wado.toml", "this is not toml [");
    write("app/nested/src/n.wado", "pub fn n() -> i32 { return 1; }\n");
    wado_in(&app)
        .args(["query", "references", "--symbol", "./src/lib.wado#helper"])
        .assert()
        .success()
        .stdout(predicate::str::contains("src/uses.wado:5:"))
        .stderr(predicate::str::contains("nested: invalid wado.toml"));
}

/// Reading deletes nothing: a generated file no clause it ran accounts for may
/// be another module's.
#[test]
fn a_query_deletes_no_generated_file() {
    let dir = tempfile::tempdir().unwrap();
    let app = generating_beside_the_source(&dir);
    write_under(
        &dir,
        "app/src/generated/other.wado",
        "#![generated(by = \"other\", sources = [])]\npub fn other() -> i32 { return 1; }\n",
    );
    let other = app.join("src/generated/other.wado");
    wado_in(&app)
        .args(["query", "references", "--symbol", "./src/lib.wado#helper"])
        .assert()
        .success();
    assert!(app.join("src/generated/greeting.wado").exists());
    assert!(other.exists(), "a symbol query deleted {}", other.display());
    wado_in(&app)
        .args(["query", "diagnostics", "src/uses.wado"])
        .assert()
        .success();
    assert!(other.exists(), "a file query deleted {}", other.display());
}

/// A generator's output belongs to the module importing it. Named by its own
/// path, a declaration in it has no users there to find or to rename.
#[test]
fn a_generators_output_is_no_module_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let app = generating_beside_the_source(&dir);
    let refused = || predicate::str::contains("`./src/generated/greeting.wado` is generated");
    let notation = "./src/generated/greeting.wado#greeting";
    for args in [
        &["query", "references", "--symbol", notation][..],
        &["edit", "rename", "--apply", notation, "hi"],
    ] {
        wado_in(&app)
            .args(args)
            .assert()
            .failure()
            .stderr(refused());
    }
}

/// An output stays one when its generator no longer runs: the analysis reads
/// what the last run left on disk.
#[test]
fn the_output_of_a_broken_generator_is_no_module_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let app = generating_beside_the_source(&dir);
    let references = |notation: &str| {
        wado_in(&app)
            .args(["query", "references", "--symbol", notation])
            .assert()
    };
    references("./src/lib.wado#helper").success();
    write_under(&dir, "gen/src/generator.wado", "this is no generator");
    references("./src/lib.wado#helper")
        .success()
        .stdout(predicate::str::contains("src/uses.wado:5:"))
        .stderr(predicate::str::contains("kiln generators could not run"));
    references("./src/generated/greeting.wado#greeting")
        .failure()
        .stderr(predicate::str::contains(
            "`./src/generated/greeting.wado` is generated",
        ));
}

/// A record names one file by its path from the package root, not every file
/// below it whose path ends alike.
#[test]
fn a_module_named_like_an_output_is_searched() {
    let dir = tempfile::tempdir().unwrap();
    let app = generating_beside_the_source(&dir);
    write_under(&dir, "app/top.idl", "anything\n");
    write_under(
        &dir,
        "app/top.wado",
        "use { greeting } from \"./top.idl\" with {\n    generator: { module: \"lib:gen\", output_dir: \"./\" },\n};\npub fn top() -> String { return greeting(); }\n",
    );
    write_under(
        &dir,
        "app/tests/greeting.wado",
        "use { helper } from \"../src/lib.wado\";\npub fn t() -> String { return `${helper()}`; }\n",
    );
    wado_in(&app)
        .args(["query", "references", "--symbol", "./src/lib.wado#helper"])
        .assert()
        .success()
        .stdout(predicate::str::contains("tests/greeting.wado:2:"));
    assert!(app.join("greeting.wado").exists());
}

/// A hand-written file in an output's place is a module, whatever a record left
/// from the generator says.
#[test]
fn a_hand_written_file_where_an_output_was_is_searched() {
    let dir = tempfile::tempdir().unwrap();
    let app = generating_beside_the_source(&dir);
    let references = || {
        wado_in(&app)
            .args(["query", "references", "--symbol", "./src/lib.wado#helper"])
            .assert()
            .success()
    };
    references();
    write_under(&dir, "app/src/uses.wado", "pub fn none() {}\n");
    write_under(
        &dir,
        "app/src/generated/greeting.wado",
        "use { helper } from \"../lib.wado\";\npub fn greeting() -> String { return `${helper()}`; }\n",
    );
    references().stdout(predicate::str::contains("generated/greeting.wado:2:"));
}

/// Outside a package a record's paths are from the directory of the module that
/// declares the generator, which `--base` may enclose.
#[test]
fn an_output_outside_a_package_is_no_module_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    generating_beside_the_source(&dir);
    write_under(&dir, "work/tools/greeting.idl", "anything\n");
    write_under(
        &dir,
        "work/tools/main.wado",
        "use { greeting } from \"./greeting.idl\" with {\n    generator: { module: \"../../gen/src/generator.wado\", output_dir: \"./generated\" },\n};\npub fn main() -> String { return greeting(); }\n",
    );
    let work = dir.path().join("work");
    let references = |notation: &str| {
        wado_in(&work)
            .args(["query", "references", "--symbol", notation])
            .assert()
    };
    references("./tools/main.wado#main").success();
    assert!(work.join("tools/generated/greeting.wado").exists());
    references("./tools/generated/greeting.wado#greeting")
        .failure()
        .stderr(predicate::str::contains(
            "`./tools/generated/greeting.wado` is generated",
        ));
}

/// What the analysis loads as an output is one, its header cut or not.
#[test]
fn an_output_whose_header_was_cut_is_no_module_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let app = generating_beside_the_source(&dir);
    let references = |notation: &str| {
        wado_in(&app)
            .args(["query", "references", "--symbol", notation])
            .assert()
    };
    references("./src/lib.wado#helper").success();
    write_under(
        &dir,
        "app/src/generated/greeting.wado",
        "pub fn greeting() -> String { return \"cut\"; }\n",
    );
    references("./src/generated/greeting.wado#greeting")
        .failure()
        .stderr(predicate::str::contains(
            "`./src/generated/greeting.wado` is generated",
        ));
}
