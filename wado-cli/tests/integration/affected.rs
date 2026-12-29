//! What a change reaches: `wado workspace affected --since` names the packages
//! and `wado test --since` runs only their files.

use std::fs;
use std::path::Path;

use predicates::prelude::*;
use tempfile::TempDir;

use crate::common::{git, wado_in, write_package};

const TEST: &str = "test \"t\" {\n    assert true;\n}\n";

/// Writes a package `name` in the directory of that name under `root`, its
/// `wado.toml` ending with `tables`.
fn package(root: &Path, name: &str, tables: &str) {
    let rest = format!("lib = \"src/lib.wado\"\n\n{tables}");
    write_package(&root.join(name), name, &rest, "lib.wado", TEST);
}

fn commit(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "c"]);
}

/// A committed workspace on the branch `work`, cut from `main`. `app` depends
/// on `mid`, which depends on `base`; `alone` depends on nothing.
fn workspace() -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("wado-workspace.toml"),
        "[workspace]\nmembers = []\n",
    )
    .unwrap();
    package(root, "base", "");
    package(
        root,
        "mid",
        "[dependencies]\n\"acme:base\" = { path = \"../base\" }\n",
    );
    package(
        root,
        "app",
        "[dependencies]\n\"acme:mid\" = { path = \"../mid\" }\n",
    );
    package(root, "alone", "");
    git(root, &["init", "-q", "-b", "main"]);
    commit(root);
    git(root, &["checkout", "-q", "-b", "work"]);
    tmp
}

fn append(path: &Path) {
    let text = fs::read_to_string(path).unwrap();
    fs::write(path, text + "\n").unwrap();
}

#[track_caller]
fn assert_affected(dir: &Path, expected: &[&str]) {
    let printed: String = expected.iter().flat_map(|name| [*name, "\n"]).collect();
    wado_in(dir)
        .args(["workspace", "affected", "--since", "main"])
        .assert()
        .success()
        .stdout(printed);
}

#[test]
fn a_change_reaches_every_package_that_depends_on_it() {
    let tmp = workspace();
    assert_affected(tmp.path(), &[]);

    append(&tmp.path().join("mid/src/lib.wado"));
    assert_affected(tmp.path(), &["app", "mid"]);
    // The answer is the workspace's, wherever it is asked.
    assert_affected(&tmp.path().join("alone/src"), &["app", "mid"]);

    append(&tmp.path().join("base/src/lib.wado"));
    assert_affected(tmp.path(), &["app", "base", "mid"]);
}

#[test]
fn a_change_reaches_through_dev_and_build_dependencies() {
    let tmp = workspace();
    let root = tmp.path();
    package(
        root,
        "tested",
        "[dev-dependencies]\n\"acme:base\" = { path = \"../base\" }\n",
    );
    package(
        root,
        "built",
        "[build-dependencies]\n\"acme:base\" = { path = \"../base\" }\n",
    );
    // Dev-dependencies may close a cycle.
    package(
        root,
        "base",
        "[dev-dependencies]\n\"acme:tested\" = { path = \"../tested\" }\n",
    );
    commit(root);
    git(root, &["branch", "-f", "main"]);

    append(&root.join("base/src/lib.wado"));
    assert_affected(root, &["app", "base", "built", "mid", "tested"]);
}

#[test]
fn committed_deleted_and_untracked_files_are_changes() {
    let tmp = workspace();
    let root = tmp.path();
    append(&root.join("alone/src/lib.wado"));
    commit(root);
    assert_affected(root, &["alone"]);

    fs::write(root.join("app/notes.txt"), "").unwrap();
    assert_affected(root, &["alone", "app"]);

    fs::remove_file(root.join("mid/src/lib.wado")).unwrap();
    assert_affected(root, &["alone", "app", "mid"]);
}

#[test]
fn a_change_on_the_other_branch_since_the_two_parted_is_not_one() {
    let tmp = workspace();
    let root = tmp.path();
    append(&root.join("alone/src/lib.wado"));
    commit(root);
    git(root, &["checkout", "-q", "main"]);
    append(&root.join("base/src/lib.wado"));
    commit(root);
    git(root, &["checkout", "-q", "work"]);
    assert_affected(root, &["alone"]);
}

#[test]
fn a_file_git_ignores_is_no_change() {
    let tmp = workspace();
    let root = tmp.path();
    fs::write(root.join("alone/.gitignore"), "build/\n").unwrap();
    commit(root);
    git(root, &["branch", "-f", "main"]);
    fs::create_dir(root.join("alone/build")).unwrap();
    fs::write(root.join("alone/build/out.wado"), "").unwrap();
    assert_affected(root, &[]);
}

#[test]
fn what_every_member_reads_reaches_every_package() {
    let all = ["alone", "app", "base", "mid"];
    let tmp = workspace();
    append(&tmp.path().join("wado-workspace.toml"));
    assert_affected(tmp.path(), &all);

    let tmp = workspace();
    fs::write(tmp.path().join("wado.lock"), "").unwrap();
    assert_affected(tmp.path(), &all);
}

#[test]
fn a_file_in_no_package_reaches_no_package() {
    let tmp = workspace();
    fs::write(tmp.path().join("notes.md"), "").unwrap();
    assert_affected(tmp.path(), &[]);
}

/// A package cut out of another takes files from it.
#[test]
fn a_new_package_reaches_the_one_it_is_cut_from() {
    let tmp = workspace();
    let root = tmp.path();
    package(&root.join("alone"), "inner", "");
    assert_affected(root, &["alone", "alone/inner"]);
}

/// A test reads anything under its package's root, a package nested there
/// included. What depends on the outer package does not read it.
#[test]
fn a_change_reaches_the_packages_around_it_but_not_their_dependents() {
    let tmp = workspace();
    let root = tmp.path();
    package(&root.join("base/tests"), "data", "");
    commit(root);
    git(root, &["branch", "-f", "main"]);
    append(&root.join("base/tests/data/src/lib.wado"));
    assert_affected(root, &["base", "base/tests/data"]);
}

/// Git reports a submodule as its directory, whatever changed in it.
#[test]
fn a_moved_submodule_reaches_the_packages_in_it() {
    let tmp = workspace();
    let root = tmp.path();
    package(root, "sub", "");
    package(&root.join("repo"), "inner", "");
    for repo in ["sub", "repo"] {
        git(&root.join(repo), &["init", "-q"]);
        commit(&root.join(repo));
    }
    package(
        root,
        "user",
        "[dependencies]\n\"acme:sub\" = { path = \"../sub\" }\n",
    );
    package(
        root,
        "deep",
        "[dependencies]\n\"acme:inner\" = { path = \"../repo/inner\" }\n",
    );
    commit(root);
    git(root, &["branch", "-f", "main"]);
    let reached = |name: &str| predicate::str::is_match(format!("(?m)^{name}$")).unwrap();
    let affected = || {
        let mut wado = wado_in(root);
        wado.args(["workspace", "affected", "--since", "main"]);
        wado.assert().success()
    };
    affected().stdout("");

    append(&root.join("sub/src/lib.wado"));
    commit(&root.join("sub"));
    affected().stdout(reached("user").and(reached("deep").not()));

    append(&root.join("repo/inner/src/lib.wado"));
    commit(&root.join("repo"));
    affected().stdout(reached("user").and(reached("deep")));
}

#[test]
fn a_change_reaches_through_an_inline_path_source() {
    let tmp = workspace();
    let root = tmp.path();
    fs::write(
        root.join("alone/src/lib.wado"),
        format!("use {{ b }} from \"lib:b\" with {{ path: \"../../base\" }};\n{TEST}"),
    )
    .unwrap();
    commit(root);
    git(root, &["branch", "-f", "main"]);
    append(&root.join("base/src/lib.wado"));
    assert_affected(root, &["alone", "app", "base", "mid"]);
}

/// A single file has no manifest to say what it reads, so any change may reach
/// it.
#[test]
fn any_change_reaches_through_a_single_file_dependency() {
    let tmp = workspace();
    let root = tmp.path();
    fs::write(root.join("one.wado"), "").unwrap();
    package(
        root,
        "single",
        "[dependencies]\n\"lib:one\" = { path = \"../one.wado\" }\n",
    );
    commit(root);
    git(root, &["branch", "-f", "main"]);
    assert_affected(root, &[]);
    fs::write(root.join("notes.md"), "").unwrap();
    assert_affected(root, &["single"]);
}

#[test]
fn a_dependency_that_is_gone_reaches_what_names_it() {
    let tmp = workspace();
    let root = tmp.path();
    fs::remove_dir_all(root.join("base")).unwrap();
    assert_affected(root, &["app", "mid"]);
}

#[test]
fn a_test_run_since_a_revision_runs_what_the_change_reaches() {
    let tmp = workspace();
    let root = tmp.path();
    fs::write(root.join("loose.wado"), TEST).unwrap();
    commit(root);
    git(root, &["branch", "-f", "main"]);
    let run = |args: &[&str]| {
        let mut wado = wado_in(root);
        wado.args([
            "test",
            "--no-cache",
            "--since",
            "main",
            "--format",
            "verbose",
        ])
        .args(args);
        wado.assert().success()
    };
    run(&[]).stderr("No file is affected since main\n");

    append(&root.join("mid/src/lib.wado"));
    run(&[]).stdout(
        predicate::str::contains("mid/src/lib.wado")
            .and(predicate::str::contains("app/src/lib.wado"))
            // A path in no package may name any file.
            .and(predicate::str::contains("loose.wado"))
            .and(predicate::str::contains("base/src/lib.wado").not())
            .and(predicate::str::contains("alone/src/lib.wado").not()),
    );
    // It narrows what the arguments name, as `--filter` does.
    run(&["mid", "alone"]).stdout(
        predicate::str::contains("mid/src/lib.wado")
            .and(predicate::str::contains("app/src/lib.wado").not())
            .and(predicate::str::contains("alone/src/lib.wado").not()),
    );
}

#[test]
fn since_needs_a_workspace_and_a_revision_git_knows() {
    let tmp = workspace();
    let root = tmp.path();
    wado_in(root)
        .args(["test", "--since", "nowhere"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("nowhere"));

    fs::remove_file(root.join("wado-workspace.toml")).unwrap();
    wado_in(root)
        .args(["test", "--since", "main"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("wado-workspace.toml"));
}

#[test]
fn a_profile_takes_every_workload() {
    let tmp = workspace();
    wado_in(tmp.path())
        .args(["test", "--pgo", "--since", "main"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--since"));
}
