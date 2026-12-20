//! `wado test` holds a package's Markdown examples to the files they quote.

use std::fs;
use std::path::Path;

use predicates::prelude::*;

use crate::common::{wado_in, write_package};

const TEST: &str = "test {\n    let x = 1;\n    assert x == 1;\n}\n";

/// A package whose `tests/a_test.wado` and `tests/b_test.wado` hold [`TEST`],
/// and whose `README.md` is `readme`.
fn package(dir: &Path, readme: &str) {
    write_package(dir, "app", "", "lib.wado", "pub fn f() {}\n");
    fs::create_dir_all(dir.join("tests")).unwrap();
    for name in ["a_test.wado", "b_test.wado"] {
        fs::write(dir.join("tests").join(name), TEST).unwrap();
    }
    fs::write(dir.join("README.md"), readme).unwrap();
}

#[test]
fn a_readme_that_quotes_compiled_files_passes() {
    let tmp = tempfile::tempdir().unwrap();
    package(
        tmp.path(),
        "# App\n\n<!-- {\"source\": \"./tests/a_test.wado\"} -->\n\n```wado\nlet x = 1;\nassert x == 1;\n```\n\n```text\nsketch(...)\n```\n",
    );
    wado_in(tmp.path())
        .args(["test", "--no-run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("markdown example").not());
}

#[test]
fn tap_counts_each_markdown_file_as_a_test_point() {
    let tmp = tempfile::tempdir().unwrap();
    package(tmp.path(), "# App\n\n```wado\nlet x = 1;\n```\n");
    fs::write(tmp.path().join("NOTES.md"), "# Notes\n").unwrap();
    wado_in(tmp.path())
        .args(["test", "--no-run", "--format", "tap"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("1..5\n"))
        .stdout(predicate::str::contains("\nok - ./NOTES.md\n"))
        .stdout(predicate::str::contains("\nnot ok - ./README.md\n"))
        .stdout(predicate::str::contains("README.md:3: a `wado` block"));
}

#[test]
fn each_broken_rule_fails_at_its_fence() {
    let tmp = tempfile::tempdir().unwrap();
    package(
        tmp.path(),
        "# App\n\
         \n\
         ```wado\n\
         let x = 1;\n\
         ```\n\
         \n\
         <!-- {\"source\": \"./tests/a_test.wado\"} -->\n\
         ```wado\n\
         let x = 2;\n\
         ```\n\
         \n\
         <!-- {\"source\": \"./tests/b_test.wado\"} -->\n\
         ```wado\n\
         let x = 1;\n\
         ```\n\
         \n\
         <!-- {\"source\": \"../elsewhere.wado\"} -->\n\
         ```wado\n\
         let x = 1;\n\
         ```\n\
         \n\
         <!-- {\"fixture\": \"a.wado\"} -->\n\
         ```wado\n\
         let x = 1;\n\
         ```\n",
    );
    wado_in(tmp.path())
        .args(["test", "--no-run", "--exclude", "tests/b_test.wado"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("markdown example failures:"))
        .stdout(predicate::str::contains(
            "README.md:3\n        a `wado` block of a package's README.md names the file it quotes",
        ))
        .stdout(predicate::str::contains(
            "README.md:8\n        `./tests/a_test.wado` does not hold this block verbatim",
        ))
        .stdout(predicate::str::contains(
            "README.md:13\n        this run does not compile `./tests/b_test.wado`",
        ))
        .stdout(predicate::str::contains(
            "README.md:18\n        `../elsewhere.wado` lies outside the package",
        ))
        .stdout(predicate::str::contains(
            "README.md:23\n        the reference has an unknown key `fixture`",
        ));
}
