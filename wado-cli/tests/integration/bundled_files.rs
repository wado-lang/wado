//! Test files `wado test` compiles as one program are reported, cached and
//! failed as files compiled apart are.

use std::fs;
use std::path::Path;

use tempfile::TempDir;

use crate::common::wado_in;

const MANIFEST: &str = "[package]\nnamespace = \"acme\"\nname = \"bundled\"\nversion = \"0.1.0\"\n";

/// Longer than the tests of it, so files importing it compile together.
const LIB: &str = "\
/// The number after `n`, and what every test file of the package reads.
pub fn next(n: i32) -> i32 {
    return n + 1;
}

/// The number before `n`, and what no test file of the package reads.
pub fn previous(n: i32) -> i32 {
    return n - 1;
}
";

/// A file whose one test, named alike in every file, holds `body`.
fn test_of(body: &str) -> String {
    format!("use {{ next }} from \"./lib.wado\";\n\ntest \"next\" {{\n    {body}\n}}\n")
}

fn package(tests: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("wado.toml"), MANIFEST).unwrap();
    fs::write(dir.path().join("lib.wado"), LIB).unwrap();
    for (name, body) in tests {
        fs::write(dir.path().join(name), test_of(body)).unwrap();
    }
    dir
}

fn append(path: &Path, text: &str) {
    let held = fs::read_to_string(path).unwrap();
    fs::write(path, held + text).unwrap();
}

/// Keep the library longer than tests that grew, so they still compile
/// together.
fn lengthen_lib(dir: &TempDir) {
    let more = LIB.replace("fn ", "fn other_");
    append(&dir.path().join("lib.wado"), &more);
}

/// What `wado test` prints in `dir`, once it has succeeded or not as `passes`
/// says.
fn run(dir: &Path, passes: bool) -> String {
    run_with(dir, &[], passes)
}

fn run_with(dir: &Path, options: &[&str], passes: bool) -> String {
    let output = wado_in(dir)
        .args(["test", "--format", "verbose"])
        .args(options)
        .output()
        .unwrap();
    let mut text = String::from_utf8(output.stdout).unwrap();
    text.push_str(&String::from_utf8(output.stderr).unwrap());
    assert_eq!(output.status.success(), passes, "{text}");
    text
}

fn has_line(text: &str, start: &str) -> bool {
    text.lines().any(|line| {
        let line = line.split_once("] ").map_or(line, |(_, rest)| rest);
        line.starts_with(start)
    })
}

#[test]
fn a_failing_test_fails_its_own_file() {
    let dir = package(&[
        ("a_test.wado", "assert next(1) == 2;"),
        ("b_test.wado", "assert next(1) == 3;"),
    ]);
    let text = run(dir.path(), false);
    assert!(text.contains("1 passed, 1 failed"), "{text}");
    assert!(text.contains("/b_test.wado:4"), "{text}");
    // Only the file whose test failed runs again.
    let again = run(dir.path(), false);
    assert!(has_line(&again, "Cached ./a_test.wado"), "{again}");
    assert!(has_line(&again, "Compiled ./b_test.wado"), "{again}");
}

#[test]
fn a_file_that_does_not_compile_fails_alone() {
    let dir = package(&[
        ("a_test.wado", "assert next(1) == 2;"),
        ("b_test.wado", "assert next(true) == 2;"),
        ("c_test.wado", "assert next(2) == 3;"),
    ]);
    let text = run(dir.path(), false);
    assert!(has_line(&text, "Compiled ./a_test.wado"), "{text}");
    assert!(has_line(&text, "FAILED to compile ./b_test.wado"), "{text}");
    assert!(has_line(&text, "Compiled ./c_test.wado"), "{text}");
    assert!(text.contains("2 passed, 0 failed"), "{text}");
}

#[test]
fn a_global_that_traps_fails_only_the_file_that_declares_it() {
    let dir = package(&[
        ("a_test.wado", "assert next(1) == 2;"),
        ("b_test.wado", "assert BAD == 0;"),
    ]);
    let declaration = "\nglobal BAD: i32 = 1 / next(-1);\n";
    append(&dir.path().join("b_test.wado"), declaration);
    lengthen_lib(&dir);
    let text = run(dir.path(), false);
    assert!(text.contains("1 passed, 1 failed"), "{text}");
    let again = run(dir.path(), false);
    assert!(has_line(&again, "Cached ./a_test.wado"), "{again}");
}

#[test]
fn a_global_that_traps_fails_only_the_file_that_reads_it() {
    let dir = package(&[
        ("a_test.wado", "assert GOOD == 2;"),
        ("b_test.wado", "assert BAD == 0;"),
    ]);
    let globals = "pub global GOOD: i32 = next(1);\npub global BAD: i32 = 1 / next(-1);\n";
    append(&dir.path().join("lib.wado"), globals);
    for (file, global) in [("a_test.wado", "GOOD"), ("b_test.wado", "BAD")] {
        let import = format!("\nuse {{ {global} }} from \"./lib.wado\";\n");
        append(&dir.path().join(file), &import);
    }
    let text = run(dir.path(), false);
    assert!(text.contains("1 passed, 1 failed"), "{text}");
    let again = run(dir.path(), false);
    assert!(has_line(&again, "Cached ./a_test.wado"), "{again}");
}

/// Their export names stay apart where the digits of a file's number and a
/// test's meet.
#[test]
fn a_program_holds_many_files_of_many_tests() {
    let names: Vec<String> = (0..12).map(|i| format!("t{i}_test.wado")).collect();
    let tests: Vec<(&str, &str)> = names
        .iter()
        .map(|n| (&**n, "assert next(1) == 2;"))
        .collect();
    let dir = package(&tests);
    let more = "\ntest \"next\" { assert next(2) == 3; }\n".repeat(11);
    for name in &names {
        append(&dir.path().join(name), &more);
    }
    lengthen_lib(&dir);
    let text = run_with(dir.path(), &["-p", "1"], true);
    assert!(text.contains("144 passed, 0 failed"), "{text}");
}

#[test]
fn an_impl_in_one_file_changes_no_other() {
    let dir = package(&[
        (
            "a_test.wado",
            "assert shown(&Point { x: 1 }) == \"general\";",
        ),
        ("b_test.wado", "assert shown(&Point { x: 1 }) == \"b\";"),
        (
            "c_test.wado",
            "assert shown(&Point { x: 1 }) == \"general\";",
        ),
    ]);
    append(
        &dir.path().join("lib.wado"),
        "\
pub struct Point {
    pub x: i32,
}

pub trait Name with () {
    fn name(&self) -> String;
}

impl<T: Eq> Name for T {
    fn name(&self) -> String {
        return \"general\";
    }
}

pub fn shown<T: Name>(t: &T) -> String {
    return t.name();
}
",
    );
    for file in ["a_test.wado", "b_test.wado", "c_test.wado"] {
        let import = "\nuse { Name, Point, shown } from \"./lib.wado\";\n";
        append(&dir.path().join(file), import);
    }
    append(
        &dir.path().join("b_test.wado"),
        "impl Name for Point { fn name(&self) -> String { return \"b\"; } }\n",
    );
    let text = run(dir.path(), true);
    assert!(text.contains("3 passed, 0 failed"), "{text}");
}

#[test]
fn an_edit_reruns_a_file_that_reads_a_module_as_text() {
    let other = "pub fn three() -> i32 { return 3; }\n";
    let len = other.len();
    let reads_text = format!("assert #include_str(\"./other.wado\").len() == {len};");
    let dir = package(&[
        ("a_test.wado", &reads_text),
        ("b_test.wado", "assert three() == next(2);"),
    ]);
    fs::write(dir.path().join("other.wado"), other).unwrap();
    append(
        &dir.path().join("b_test.wado"),
        "\nuse { three } from \"./other.wado\";\n",
    );
    run(dir.path(), true);
    append(&dir.path().join("other.wado"), "\n");
    let edited = run(dir.path(), false);
    assert!(edited.contains("1 passed, 1 failed"), "{edited}");
}

#[test]
fn an_edit_reruns_the_files_that_read_it() {
    let dir = package(&[
        ("a_test.wado", "assert next(1) == 2;"),
        ("b_test.wado", "assert next(2) == 3;"),
    ]);
    run(dir.path(), true);
    fs::write(
        dir.path().join("b_test.wado"),
        test_of("assert next(3) == 4;"),
    )
    .unwrap();
    let edited = run(dir.path(), true);
    assert!(has_line(&edited, "Cached ./a_test.wado"), "{edited}");
    assert!(has_line(&edited, "Compiled ./b_test.wado"), "{edited}");

    fs::write(dir.path().join("lib.wado"), format!("{LIB}\n")).unwrap();
    let shared = run(dir.path(), true);
    assert!(has_line(&shared, "Compiled ./a_test.wado"), "{shared}");
    assert!(has_line(&shared, "Compiled ./b_test.wado"), "{shared}");
}
