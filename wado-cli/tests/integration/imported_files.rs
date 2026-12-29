//! Which discovered files `wado test` compiles on their own: every one but a
//! file with no `test` block that a file compiled on its own already imports.

use std::fs;
use std::path::Path;

use crate::common::wado_in;

/// A package whose `files` are each a path and its source, its manifest one of
/// them where it holds more than the package's name.
fn write_package(root: &Path, files: &[(&str, &str)]) {
    let manifest = "[package]\nnamespace = \"acme\"\nname = \"reach\"\nversion = \"0.1.0\"\n";
    for (path, source) in [("wado.toml", manifest)].iter().chain(files) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
}

/// What a run of `args` over `files` compiled on its own, in path order, once
/// it has succeeded or not as `passes` says.
fn compiled(files: &[(&str, &str)], args: &[&str], passes: bool) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path(), files);
    let output = wado_in(tmp.path())
        .args(["test", "--no-cache", "--format", "verbose"])
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.success(), passes, "{stdout}{stderr}");
    let mut paths: Vec<String> = stdout
        .lines()
        .chain(stderr.lines())
        .filter_map(|line| {
            let (_, rest) = line
                .split_once("] Compiled ")
                .or_else(|| line.split_once("] FAILED to compile "))?;
            Some(rest.split(' ').next().unwrap().to_string())
        })
        .collect();
    paths.sort();
    paths
}

const LIB: (&str, &str) = ("src/lib.wado", "pub fn one() -> i32 {\n    return 1;\n}\n");
const LIB_TEST: (&str, &str) = (
    "tests/lib_test.wado",
    "use { one } from \"../src/lib.wado\";\n\ntest \"one\" {\n    assert one() == 1;\n}\n",
);

#[test]
fn a_file_without_tests_compiles_with_the_file_importing_it() {
    // `deep.wado` is reached through `mid.wado`, itself left to its importer.
    // `main.wado` has no importer, so nothing else would compile it.
    let files = [
        ("src/deep.wado", "pub fn two() -> i32 {\n    return 2;\n}\n"),
        ("src/mid.wado", "pub use { two } from \"./deep.wado\";\n"),
        (
            "src/main.wado",
            "use { two } from \"./mid.wado\";\n\nexport fn run() {\n    let _n = two();\n}\n",
        ),
        (
            "tests/mid_test.wado",
            "use { two } from \"../src/mid.wado\";\n\ntest \"two\" {\n    assert two() == 2;\n}\n",
        ),
    ];
    assert_eq!(
        compiled(&files, &[], true),
        ["./src/main.wado", "./tests/mid_test.wado"]
    );
}

#[test]
fn an_importer_judges_a_function_nothing_calls() {
    // The pattern is out of range for `u8`, which only the instance shows.
    let lib = "\
fn check<T>(x: T) -> i32 {
    return match x { 300 => 1, _ => 0 };
}

pub fn small(n: u8) -> i32 {
    return check(n);
}

pub fn one() -> i32 {
    return 1;
}
";
    assert_eq!(
        compiled(&[("src/lib.wado", lib), LIB_TEST], &[], false),
        ["./tests/lib_test.wado"]
    );
}

#[test]
fn a_file_naming_its_world_is_compiled() {
    // Only a compile entered at the file holds it to the world it names.
    let tool = "\
use { Command } from \"wasi:cli\";

export(Command::absent) fn main() {
}

pub fn one() -> i32 {
    return 1;
}
";
    assert_eq!(
        compiled(&[("src/lib.wado", tool), LIB_TEST], &[], false),
        ["./src/lib.wado", "./tests/lib_test.wado"]
    );
}

#[test]
fn a_file_left_to_its_importer_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path(), &[LIB, LIB_TEST]);
    let output = wado_in(tmp.path())
        .args(["test", "--no-cache", "--format", "tap"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("\n1..2\n"), "{stdout}");
    assert!(
        stdout.contains(
            "ok - ./src/lib.wado # SKIP no test blocks; compiled with a file that imports it"
        ),
        "{stdout}"
    );
    assert!(stdout.contains("compile: 1 ok, 0 failed"), "{stdout}");
    assert!(
        stdout
            .contains("imported: 1 files (no test blocks; compiled with a file that imports them)"),
        "{stdout}"
    );
}

#[test]
fn an_error_in_an_imported_file_fails_the_run() {
    let broken = (
        LIB.0,
        "pub fn one() -> i32 {\n    return 1;\n}\n\nfn unused() -> i32 {\n    return \"\";\n}\n",
    );
    assert_eq!(
        compiled(&[broken, LIB_TEST], &[], false),
        ["./tests/lib_test.wado"]
    );
}

#[test]
fn a_file_named_on_the_command_line_compiles_on_its_own() {
    assert_eq!(
        compiled(&[LIB, LIB_TEST], &["tests", LIB.0], true),
        ["./src/lib.wado", "./tests/lib_test.wado"]
    );
}

#[test]
fn a_file_whose_importer_is_filtered_out_compiles_on_its_own() {
    assert_eq!(
        compiled(&[LIB, LIB_TEST], &["--exclude", "tests/**"], true),
        ["./src/lib.wado"]
    );
}

#[test]
fn files_only_importing_each_other_are_compiled() {
    let files = [
        (
            "src/a.wado",
            "use { b } from \"./b.wado\";\n\npub fn a(n: i32) -> i32 {\n    return b(n);\n}\n",
        ),
        (
            "src/b.wado",
            "use { a } from \"./a.wado\";\n\npub fn b(n: i32) -> i32 {\n    return if n == 0 { 0 } else { a(n - 1) };\n}\n",
        ),
    ];
    assert_eq!(compiled(&files, &[], true), ["./src/a.wado"]);
}

#[test]
fn a_file_imported_from_another_package_compiles_on_its_own() {
    let files = [
        LIB,
        (
            "wado.toml",
            "[package]\nnamespace = \"acme\"\nname = \"reach\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
        ),
        (
            "other/wado.toml",
            "[package]\nnamespace = \"acme\"\nname = \"other\"\nversion = \"0.1.0\"\n\n[dependencies]\n\"acme:reach\" = { path = \"..\" }\n",
        ),
        (
            "other/lib_test.wado",
            "use { one } from \"acme:reach\";\n\ntest \"one\" {\n    assert one() == 1;\n}\n",
        ),
    ];
    assert_eq!(
        compiled(&files, &["src", "other"], true),
        ["./other/lib_test.wado", "./src/lib.wado"]
    );
}

#[test]
fn a_single_file_dependency_compiles_on_its_own() {
    // However a `use` reaches it, the file is the dependency's module, which a
    // compile of the package does not judge.
    let manifest = (
        "wado.toml",
        "[package]\nnamespace = \"acme\"\nname = \"reach\"\nversion = \"0.1.0\"\n\n[dependencies]\n\"lib:one\" = { path = \"src/lib.wado\" }\n",
    );
    assert_eq!(
        compiled(&[manifest, LIB, LIB_TEST], &[], true),
        ["./src/lib.wado", "./tests/lib_test.wado"]
    );
}

#[test]
fn a_todo_module_vouches_for_no_import() {
    // Its compile is expected to fail, so it would hide an error in `lib.wado`.
    let todo = (
        LIB_TEST.0,
        "#![TODO]\n\nuse { one } from \"../src/lib.wado\";\n\ntest \"one\" {\n    assert one() == \"\";\n}\n",
    );
    assert_eq!(
        compiled(&[LIB, todo], &[], true),
        ["./src/lib.wado", "./tests/lib_test.wado"]
    );
}

#[test]
fn a_file_without_tests_is_loaded_as_any_other() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path(), &[LIB]);
    let output = wado_in(tmp.path())
        .args(["test", "--no-cache"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    // The time is what loading took, and a file never loaded took none.
    assert!(
        stdout.contains("load:    1 ok, 0 failed  [cpu:"),
        "{stdout}"
    );
}
