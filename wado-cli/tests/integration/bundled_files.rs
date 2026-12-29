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

/// What `wado test` prints in `dir`, once it has succeeded or not as `passes`
/// says.
fn run(dir: &Path, passes: bool) -> String {
    let output = wado_in(dir)
        .args(["test", "--format", "verbose"])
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
    let path = dir.path().join("b_test.wado");
    let mut declaring = fs::read_to_string(&path).unwrap();
    declaring.push_str("\nglobal BAD: i32 = 1 / next(-1);\n");
    fs::write(&path, declaring).unwrap();
    // Longer than the declaration, so the two still compile together.
    let long = format!("{LIB}\n{}", LIB.replace("fn ", "fn other_"));
    fs::write(dir.path().join("lib.wado"), long).unwrap();
    let text = run(dir.path(), false);
    assert!(text.contains("1 passed, 1 failed"), "{text}");
    let again = run(dir.path(), false);
    assert!(has_line(&again, "Cached ./a_test.wado"), "{again}");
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
