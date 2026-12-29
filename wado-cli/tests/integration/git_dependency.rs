//! End-to-end test for a `git` dependency: a local `file://` repository is a
//! Wado source library that the consumer imports by name. Drives the real
//! `wado` binary through `update` (resolve + lock the commit) → `fetch`
//! (materialize the worktree under a temp Wado root) → `run` (compile the
//! git-sourced library into the consumer and execute), with no network.

use predicates::prelude::*;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use wado_manifest::dependency::git_lock_id;

use crate::common::{wado_in, write_app, write_library, write_package};

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn git_dependency_resolves_fetches_and_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");

    let url = greet_repository(root, "hello from git dep");

    // The consumer depends on it by git ref and imports it by name.
    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
             [dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"main\" }}\n"
        ),
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { hello } from \"lib:greet\";\n\n\
         export fn run() with Stdout {\n    println(hello());\n}\n",
    )
    .unwrap();

    // update: resolve the ref to a commit and lock it.
    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .arg("update")
        .assert()
        .success();
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(lock.contains("git+"), "lock missing git entry:\n{lock}");
    assert!(
        lock.contains("resolved-ref"),
        "lock missing resolved-ref:\n{lock}"
    );

    // run: with no prior `wado fetch`, the build path auto-materializes the
    // locked worktree, compiles the git-sourced library into the consumer, and
    // executes it.
    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from git dep"));

    let worktrees = cache
        .join(wado_manifest::cache::git_repo_relative(&url).unwrap())
        .join(".worktrees");
    assert!(
        worktrees.is_dir(),
        "run should have materialized a worktree under {}",
        worktrees.display()
    );

    // fetch is still available and idempotent against the warm cache.
    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .arg("fetch")
        .assert()
        .success();
}

/// A lock an older wado wrote, with a `version` header and a git id naming the
/// repository by its URL as written, is migrated and written back. Its pin
/// records no ref, and a branch does not name the pinned commit, so the build
/// resolves the branch again and the lock records the commit it names.
#[test]
fn a_lock_an_older_wado_wrote_is_migrated_resolving_its_branch_pins_again() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");
    let url = greet_repository(root, "hello from the locked commit");
    let locked_sha = head(&root.join("greet"));

    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
             [dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"main\" }}\n"
        ),
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { hello } from \"lib:greet\";\n\n\
         export fn run() with Stdout {\n    println(hello());\n}\n",
    )
    .unwrap();
    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .arg("update")
        .assert()
        .success();
    fs::write(
        app.join("wado.lock"),
        format!(
            "version = 1\ndeps-hash = \"\"\n\n[[package]]\n\
             id = \"git+{url}/lib:greet\"\nversion = \"0.1.0\"\n\
             resolved-ref = \"{locked_sha}\"\ndeps = []\n"
        ),
    )
    .unwrap();
    commit_greeting(&root.join("greet"), "hello from a later commit");
    let later_sha = head(&root.join("greet"));

    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from a later commit"))
        .stderr(predicate::str::contains("migrated from an older wado"));
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    let expected_id = git_lock_id(&url, None);
    assert!(lock.contains(&format!("id = \"{expected_id}\"")), "{lock}");
    assert!(lock.contains(&format!("url = \"{url}\"")), "{lock}");
    assert!(lock.contains(&later_sha), "{lock}");
    assert!(lock.contains("ref = \"main\""), "{lock}");
    assert!(!lock.contains("version = 1"), "{lock}");

    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from a later commit"))
        .stderr(predicate::str::contains("warning").not());
}

/// A ref's pin holds while the manifest declares that ref: a build after the
/// ref changes takes the commit the new ref names, and the lock records it.
#[test]
fn a_changed_ref_takes_the_commit_it_names() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");
    let url = greet_repository(root, "hello from main");
    let greet = root.join("greet");
    git(&greet, &["checkout", "-q", "-b", "next"]);
    commit_greeting(&greet, "hello from next");
    git(&greet, &["checkout", "-q", "main"]);

    let app = root.join("app");
    let declare = |git_ref: &str| {
        write_greeter(&app, &format!("{{ git = \"{url}\", ref = \"{git_ref}\" }}"));
    };
    declare("main");
    let run = || {
        wado_in(&app)
            .env("WADO_ROOT", &cache)
            .args(["run", "src/main.wado"])
            .assert()
            .success()
    };
    run().stdout(predicate::str::contains("hello from main"));

    declare("next");
    run().stdout(predicate::str::contains("hello from next"));
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(lock.contains("ref = \"next\""), "{lock}");
}

/// A path dependency's own git dependency is pinned by the consumer's lock and
/// materialized by its build, as the consumer's own is.
#[test]
fn a_dependencys_git_dependency_is_materialized() {
    let (_tmp, _, _, run) = run_through_mid(
        "\n[dependencies]\n\"lib:mid\" = { path = \"../mid\" }\n",
        "lib:mid",
    );
    run.stderr(predicate::str::contains("warning").not());
}

/// A package an inline source names, which no manifest declares, has its own git
/// dependency materialized by the consumer's build, as a declared one does.
/// `wado update` builds the consumer, so its lock pins that dependency.
#[test]
fn an_undeclared_packages_git_dependency_is_materialized() {
    let (_tmp, app, _, run) = run_through_mid("", "./inline.wado");
    run.stderr(predicate::str::contains("warning").not());
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(lock.contains("/greet\"\n"), "{lock}");
}

/// `wado fetch` fetches what the lock pins for a package no manifest declares,
/// so a frozen build from a fresh cache needs nothing more.
#[test]
fn a_fetch_takes_the_pins_no_manifest_declares() {
    let (tmp, app, _, _) = run_through_mid("", "./inline.wado");
    let cache = tmp.path().join("fresh-cache");
    let wado = |args: &[&str]| {
        wado_in(&app)
            .env("WADO_ROOT", &cache)
            .args(args)
            .assert()
            .success()
    };
    wado(&["fetch"]);
    wado(&["run", "--frozen", "src/main.wado"])
        .stdout(predicate::str::contains("hello through mid"));
}

/// While a `wado update` of another process runs, the lock it has written
/// lacks what only its builds record again, so a build or a fetch fails
/// rather than read it.
#[test]
fn a_reader_fails_while_an_update_runs_elsewhere() {
    let (_tmp, app, cache, _) = run_through_mid("", "./inline.wado");
    fs::create_dir_all(app.join("build")).unwrap();
    let update = fs::File::create(app.join("build/wado.lock.update")).unwrap();
    update.lock().unwrap();
    for args in [&["fetch"][..], &["run", "--no-cache", "src/main.wado"]] {
        wado_in(&app)
            .env("WADO_ROOT", &cache)
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("`wado update` is running"));
    }
}

/// Offline, `wado update` keeps what the lock pins, since it can list nothing:
/// what a manifest declares and what only a build reached alike.
#[test]
fn an_offline_update_keeps_the_lock_pins() {
    for (dependencies, specifier) in [
        (
            "\n[dependencies]\n\"lib:mid\" = { path = \"../mid\" }\n",
            "lib:mid",
        ),
        ("", "./inline.wado"),
    ] {
        let (_tmp, app, cache, _) = run_through_mid(dependencies, specifier);
        let before = fs::read_to_string(app.join("wado.lock")).unwrap();
        wado_in(&app)
            .env("WADO_ROOT", &cache)
            .args(["update", "--offline"])
            .assert()
            .success();
        assert_eq!(fs::read_to_string(app.join("wado.lock")).unwrap(), before);
    }
}

/// An update whose build fails leaves the lock as it was, byte for byte, though
/// it wrote a moved pin first and repaired a lock that was not one: the fresh
/// lock lacks what only a build records.
#[test]
fn a_failed_update_leaves_the_lock_as_it_was() {
    let unreadable: &[u8] = b"\xff not a lock\n";
    for unreadable in [None, Some(unreadable)] {
        let tmp = tempfile::tempdir().unwrap();
        let app = greet_consumer(tmp.path());
        let cache = tmp.path().join("wado-cache");
        let wado = |args: &[&str]| wado_in(&app).env("WADO_ROOT", &cache).args(args).assert();
        wado(&["update"]).success();
        if let Some(bytes) = unreadable {
            fs::write(app.join("wado.lock"), bytes).unwrap();
        }
        let before = fs::read(app.join("wado.lock")).unwrap();
        commit_greeting(&tmp.path().join("greet"), "hello from a later greet");
        let gone = tmp.path().join("gone");
        fs::write(
            app.join("src/broken.wado"),
            format!(
                "use {{ gone }} from \"lib:gone\" with {{ git: \"file://{}\", ref: \"main\" }};\n\
                 test {{ gone(); }}\n",
                gone.display()
            ),
        )
        .unwrap();
        wado(&["update"]).failure();
        assert_eq!(fs::read(app.join("wado.lock")).unwrap(), before);
    }
}

/// A build-dependency `wado fetch` cannot fetch fails it.
#[test]
fn a_fetch_fails_on_a_generator_it_cannot_fetch() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    let gone = tmp.path().join("gone");
    write_app(
        &app,
        &format!(
            "[build-dependencies]\n\"lib:gen\" = {{ git = \"file://{}\", ref = \"main\" }}\n",
            gone.display()
        ),
        &printing_hello_of("core:cli"),
    );
    wado_in(&app)
        .env("WADO_ROOT", tmp.path().join("wado-cache"))
        .arg("fetch")
        .assert()
        .failure()
        .stderr(predicate::str::contains("build-dependencies"));
}

/// Write `inline.wado` into the app under `root`, re-exporting `item` of `mid`
/// from an inline source, under a key no manifest of these tests declares.
fn write_inline(root: &Path, item: &str) {
    let src = root.join("app/src");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("inline.wado"),
        format!("pub use {{ {item} }} from \"lib:inline\" with {{ path: \"../../mid\" }};\n"),
    )
    .unwrap();
}

/// Run an app that imports `mid` as `specifier`, its manifest ending in
/// `dependencies`, where `mid` depends on a git package no build has
/// materialized yet. Answers the directory the run is in, with the app's
/// directory, the cache and the run.
fn run_through_mid(
    dependencies: &str,
    specifier: &str,
) -> (
    tempfile::TempDir,
    PathBuf,
    PathBuf,
    assert_cmd::assert::Assert,
) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");
    let url = greet_repository(root, "hello through mid");

    // A dev-dependency of `mid` is its own tests', which no build of the app
    // resolves: this one could not be.
    let gone = root.join("gone.git");
    let mid = root.join("mid");
    fs::create_dir_all(mid.join("src")).unwrap();
    fs::write(
        mid.join("wado.toml"),
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"mid\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n\n\
             [dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"main\" }}\n\n\
             [dev-dependencies]\n\"lib:gone\" = {{ git = \"file://{}\", ref = \"main\" }}\n",
            gone.display()
        ),
    )
    .unwrap();
    fs::write(
        mid.join("src/lib.wado"),
        "use { hello } from \"lib:greet\";\npub fn mid() -> String { return hello(); }\n",
    )
    .unwrap();
    write_inline(root, "mid");

    let app = root.join("app");
    write_app(
        &app,
        &format!("[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n{dependencies}"),
        &format!(
            "use {{ println, Stdout }} from \"core:cli\";\n\
             use {{ mid }} from \"{specifier}\";\n\n\
             export fn run() with Stdout {{\n    println(mid());\n}}\n"
        ),
    );
    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .arg("update")
        .assert()
        .success();
    let run = wado_in(&app)
        .env("WADO_ROOT", &cache)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello through mid"));
    (tmp, app, cache, run)
}

/// `wado tool` runs a git tool's command with what the tool depends on pinned
/// by the consumer's lock, a program it evaluates included, and writes nothing
/// into the cached checkout.
#[test]
fn a_git_tools_dependencies_are_pinned_by_the_consumers_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");
    let greet_url = greet_repository(root, "hello from a tool");

    let tool = root.join("say");
    write_package(
        &tool,
        "say",
        &format!(
            "\n[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
             [dependencies]\n\"lib:greet\" = {{ git = \"{greet_url}\", ref = \"main\" }}\n"
        ),
        "main.wado",
        r#"use { print, println, Stdout } from "core:cli";
use { eval, EvalHost } from "core:eval";
use { hello } from "lib:greet";

export fn run() with (EvalHost, Stdout) {
    println(hello());
    let out = eval(`use { println, Stdout } from "core:cli";
use { hello } from "lib:greet";
export fn run() with Stdout { println(hello()); }`).unwrap();
    print(out.stdout);
}
"#,
    );
    git(&tool, &["init", "-q", "-b", "main"]);
    git(&tool, &["add", "-A"]);
    git(&tool, &["commit", "-q", "-m", "say"]);

    let app = root.join("app");
    write_app(
        &app,
        &format!(
            "[dev-dependencies]\n\"acme:say\" = {{ git = \"file://{}\", ref = \"main\" }}\n",
            tool.display()
        ),
        "export fn run() {}\n",
    );

    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .args(["tool", "acme:say"])
        .assert()
        .success()
        .stdout("hello from a tool\nhello from a tool\n");

    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(
        lock.contains(&git_lock_id(&greet_url, None)),
        "the consumer's lock pins the tool's dependency:\n{lock}"
    );
    let written: Vec<_> = walk(&cache)
        .into_iter()
        .filter(|path| {
            let names: Vec<_> = path.iter().collect();
            let checkout = names.iter().position(|name| *name == ".worktrees");
            checkout.is_some_and(|at| {
                names[at..].iter().any(|name| *name == "build")
                    || path.file_name() == Some(OsStr::new("wado.lock"))
            })
        })
        .collect();
    assert!(written.is_empty(), "wrote into the cache: {written:?}");
}

/// Every file under `dir`, at any depth.
fn walk(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .flat_map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

/// Commit a library package `acme:greet`, whose `hello` returns `greeting`, to
/// a git repository under `root`, answering its URL.
fn greet_repository(root: &Path, greeting: &str) -> String {
    let greet = root.join("greet");
    write_library(&greet, "greet", "");
    git(&greet, &["init", "-q", "-b", "main"]);
    commit_greeting(&greet, greeting);
    format!("file://{}", greet.display())
}

/// Two dependency keys may name one git package, and a build takes its one pin
/// for both.
#[test]
fn two_keys_for_one_git_package_share_its_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let url = greet_repository(root, "hello from one package");
    let app = root.join("app");
    write_app(
        &app,
        &format!(
            "[dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"main\" }}\n\
             \"lib:hi\" = {{ git = \"{url}\", ref = \"main\" }}\n"
        ),
        &printing_hello("use { hello } from \"lib:greet\";\nuse { hello as hi } from \"lib:hi\";"),
    );
    wado_in(&app)
        .env("WADO_ROOT", root.join("wado-cache"))
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from one package"));
}

/// An abbreviated commit the clone holds resolves under `--offline`: what the
/// cache holds is read as usual.
#[test]
fn an_abbreviated_commit_the_clone_holds_resolves_offline() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let url = greet_repository(root, "hello from the commit");
    let short = &head(&root.join("greet"))[..7];
    let script = root.join("script");
    fs::create_dir_all(&script).unwrap();
    fs::write(
        script.join("main.wado"),
        format!(
            "use {{ println, Stdout }} from \"core:cli\";\n\
             use {{ hello }} from \"lib:greet\" with {{ git: \"{url}\", ref: \"{short}\" }};\n\n\
             export fn run() with Stdout {{\n    println(hello());\n}}\n"
        ),
    )
    .unwrap();
    let run = |flags: &[&str]| {
        wado_in(&script)
            .env("WADO_ROOT", root.join("wado-cache"))
            .args(["run", "--no-cache"])
            .args(flags)
            .arg("main.wado")
            .assert()
            .success()
            .stdout(predicate::str::contains("hello from the commit"))
    };
    run(&[]);
    run(&["--offline"]);
}

/// A commit the clone holds checks its packages out under `--offline`: a
/// repository with no submodules needs nothing from its remote.
#[test]
fn a_package_the_clone_holds_checks_out_offline() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");
    let url = greet_repository(root, "hello from the clone");
    let app = root.join("app");
    write_greeter(&app, &format!("{{ git = \"{url}\", ref = \"main\" }}"));
    let run = |flags: &[&str]| {
        wado_in(&app)
            .env("WADO_ROOT", &cache)
            .args(["run", "--no-cache"])
            .args(flags)
            .arg("src/main.wado")
            .assert()
            .success()
            .stdout(predicate::str::contains("hello from the clone"))
    };
    run(&[]);
    let worktrees = cache
        .join(wado_manifest::cache::git_repo_relative(&url).unwrap())
        .join(".worktrees");
    for entry in fs::read_dir(&worktrees).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "packages") {
            fs::remove_dir_all(path).unwrap();
        }
    }
    run(&["--offline"]);
}

/// Commit a `greet` whose `hello` returns `greeting` to the repository at
/// `greet`.
fn commit_greeting(greet: &Path, greeting: &str) {
    fs::write(
        greet.join("src/lib.wado"),
        format!("pub fn hello() -> String {{\n    return \"{greeting}\";\n}}\n"),
    )
    .unwrap();
    git(greet, &["add", "-A"]);
    git(greet, &["commit", "-q", "-m", greeting]);
}

/// The commit the repository at `dir` has checked out.
fn head(dir: &Path) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A workspace member's own lock, which a build of the member cannot read
/// apart from the workspace's, is merged into the workspace's lock, pins and
/// all, and removed.
#[test]
fn a_members_own_lock_is_merged_into_the_workspaces() {
    let (_tmp, workspace, app, locked_sha, run) =
        run_a_member_with_its_own_lock(None, current_member_lock);
    run.stdout(predicate::str::contains("hello from the locked commit"))
        .stderr(predicate::str::contains("merged into"));
    assert!(!app.join("wado.lock").exists());
    let lock = fs::read_to_string(workspace.join("wado.lock")).unwrap();
    assert!(lock.contains(&locked_sha), "{lock}");
}

/// A member's own lock an older wado wrote records no ref, so its pin under a
/// branch is resolved again through the merge.
#[test]
fn a_members_lock_an_older_wado_wrote_is_merged_resolving_its_branch_pins_again() {
    let (_tmp, workspace, _app, locked_sha, run) =
        run_a_member_with_its_own_lock(None, |url, sha| {
            format!(
                "version = 1\ndeps-hash = \"\"\n\n[[package]]\n\
                 id = \"git+{url}/lib:greet\"\nversion = \"0.1.0\"\n\
                 resolved-ref = \"{sha}\"\ndeps = []\n"
            )
        });
    run.stdout(predicate::str::contains("hello from a later commit"));
    let lock = fs::read_to_string(workspace.join("wado.lock")).unwrap();
    assert!(!lock.contains(&locked_sha), "{lock}");
    assert!(lock.contains("ref = \"main\""), "{lock}");
}

/// `wado update --locked` refuses to merge a member's lock away, even one that
/// leaves the workspace's lock as it was, and leaves both in place.
#[test]
fn a_locked_update_refuses_to_merge_a_members_lock_away() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let app = workspace.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        app.join("src/lib.wado"),
        "pub fn one() -> i32 { return 1; }\n",
    )
    .unwrap();
    fs::write(
        workspace.join("wado-workspace.toml"),
        "[workspace]\nmembers = [\"app\"]\n",
    )
    .unwrap();
    let update = |args: &[&str]| {
        wado_in(&workspace)
            .env("WADO_ROOT", tmp.path().join("wado-cache"))
            .args(args)
            .assert()
    };
    update(&["update"]).success();
    let lock = fs::read(workspace.join("wado.lock")).unwrap();
    fs::write(app.join("wado.lock"), &lock).unwrap();
    update(&["update", "--locked"])
        .failure()
        .stderr(predicate::str::contains("--locked forbids"));
    assert_eq!(fs::read(app.join("wado.lock")).unwrap(), lock);
}

/// A member's lock in the current format, pinning `greet` at `sha` by `main`.
fn current_member_lock(url: &str, sha: &str) -> String {
    let id = git_lock_id(url, None);
    format!(
        "[[package]]\nid = \"{id}\"\nversion = \"0.1.0\"\n\
         url = \"{url}\"\nresolved-ref = \"{sha}\"\nref = \"main\"\ndeps = []\n"
    )
}

/// A workspace lock that is not one is written afresh before a member's own
/// lock is merged into it, and its pin wins.
#[test]
fn an_unreadable_workspace_lock_is_written_afresh_before_a_members_is_merged() {
    let (_tmp, workspace, app, locked_sha, run) =
        run_a_member_with_its_own_lock(Some("<<<<<<< HEAD\n"), current_member_lock);
    run.stdout(predicate::str::contains("hello from a later commit"))
        .stderr(predicate::str::contains("refreshed").and(predicate::str::contains("merged into")));
    assert!(!app.join("wado.lock").exists());
    let lock = fs::read_to_string(workspace.join("wado.lock")).unwrap();
    assert!(!lock.contains(&locked_sha), "{lock}");
}

/// Run the member `app` of a workspace, which pins `greet` at an older commit
/// in a lock of its own, which `member_lock` writes from the repository URL
/// and that commit, where the workspace's lock holds `workspace_lock`.
/// Answers the directory the run is in, the workspace, the member, the
/// commit the member's lock pins, and the run.
fn run_a_member_with_its_own_lock(
    workspace_lock: Option<&str>,
    member_lock: impl Fn(&str, &str) -> String,
) -> (
    tempfile::TempDir,
    PathBuf,
    PathBuf,
    String,
    assert_cmd::assert::Assert,
) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");
    let url = greet_repository(root, "hello from the locked commit");
    let locked_sha = head(&root.join("greet"));
    commit_greeting(&root.join("greet"), "hello from a later commit");

    let workspace = root.join("ws");
    let app = workspace.join("app");
    write_greeter(&app, &format!("{{ git = \"{url}\", ref = \"main\" }}"));
    fs::write(
        workspace.join("wado-workspace.toml"),
        "[workspace]\nmembers = [\"app\"]\n",
    )
    .unwrap();
    fs::write(app.join("wado.lock"), member_lock(&url, &locked_sha)).unwrap();
    if let Some(text) = workspace_lock {
        fs::write(workspace.join("wado.lock"), text).unwrap();
    }

    let run = wado_in(&app)
        .env("WADO_ROOT", &cache)
        .args(["run", "src/main.wado"])
        .assert()
        .success();
    (tmp, workspace, app, locked_sha, run)
}

/// A member's own lock is merged into the workspace's whichever member a build
/// starts from, before the build acquires anything the lock pins.
#[test]
fn building_another_member_merges_a_members_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let url = greet_repository(root, "hello from the locked commit");
    let locked_sha = head(&root.join("greet"));
    let workspace = root.join("ws");
    let app = workspace.join("app");
    write_greeter(&app, &format!("{{ git = \"{url}\", ref = \"main\" }}"));
    let id = git_lock_id(&url, None);
    fs::write(
        app.join("wado.lock"),
        format!(
            "[[package]]\nid = \"{id}\"\nversion = \"0.1.0\"\n\
             url = \"{url}\"\nresolved-ref = \"{locked_sha}\"\nref = \"main\"\ndeps = []\n"
        ),
    )
    .unwrap();
    let other = workspace.join("other");
    write_app(&other, "", "export fn run() { }\n");
    fs::write(
        workspace.join("wado-workspace.toml"),
        "[workspace]\nmembers = [\"app\", \"other\"]\n",
    )
    .unwrap();

    wado_in(&other)
        .env("WADO_ROOT", root.join("wado-cache"))
        .args(["check", "src/main.wado"])
        .assert()
        .success();
    assert!(!app.join("wado.lock").exists());
    let lock = fs::read_to_string(workspace.join("wado.lock")).unwrap();
    assert!(lock.contains(&locked_sha), "{lock}");
}

/// A package `root/app` that takes `greet_repository`'s `main` without a lock.
fn greet_consumer(root: &Path) -> PathBuf {
    let url = greet_repository(root, "hello");
    let app = root.join("app");
    write_app(
        &app,
        &format!("[dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"main\" }}\n"),
        "use { hello } from \"lib:greet\";\nexport fn run() { hello(); }\n",
    );
    app
}

/// `wado query` resolves a git dependency no lock pins, as a build does, and
/// records it in the lock.
#[test]
fn a_query_pins_an_unpinned_git_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    let app = greet_consumer(tmp.path());
    wado_in(&app)
        .env("WADO_ROOT", tmp.path().join("wado-cache"))
        .args(["query", "diagnostics", "src/main.wado"])
        .assert()
        .success()
        .stderr(predicate::str::contains("warning: refreshed"));
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(lock.contains(&head(&tmp.path().join("greet"))), "{lock}");
}

/// Under `--locked`, a query whose answer needs a pin the lock lacks fails, as
/// a build does, rather than answering from a resolution it cannot record.
#[test]
fn a_locked_query_fails_where_the_lock_would_change() {
    let tmp = tempfile::tempdir().unwrap();
    let app = greet_consumer(tmp.path());
    wado_in(&app)
        .env("WADO_ROOT", tmp.path().join("wado-cache"))
        .args(["query", "diagnostics", "--locked", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--locked forbids"));
    assert!(!app.join("wado.lock").exists());
}

/// Under `--locked`, a query whose generator would pin what the lock lacks
/// fails, though the query answers past a generator that fails otherwise.
#[test]
fn a_locked_query_fails_where_a_generator_would_change_the_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let greet_url = greet_repository(root, "hello");
    let gen_url = git_generator(root, &greet_url);
    let app = consumer_of_generator(
        root,
        &format!("[build-dependencies]\n\"lib:gen\" = {{ git = \"{gen_url}\", ref = \"main\" }}\n"),
        "module: \"lib:gen\", options: { verbose: false }",
    );
    wado_in(&app)
        .env("WADO_ROOT", root.join("wado-cache"))
        .args([
            "query",
            "definition",
            "--line",
            "5",
            "--column",
            "13",
            "--locked",
            "src/main.wado",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--locked forbids"));
    assert!(!app.join("wado.lock").exists());
}

/// A git `[build-dependencies]` generator compiles from its commit, its own
/// dependencies pinned by the consumer's lock beside it, never by a lock the
/// generator's repository holds. A pin holds until `wado update`.
#[test]
fn a_git_generator_runs_with_its_dependencies_pinned_by_the_consumer() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");
    let greet_url = greet_repository(root, "hello from the pinned greet");
    let gen_url = git_generator(root, &greet_url);

    let app = root.join("app");
    write_app(
        &app,
        &format!("[build-dependencies]\n\"lib:gen\" = {{ git = \"{gen_url}\", ref = \"main\" }}\n"),
        r#"use { println, Stdout } from "core:cli";
use { greeting } from "./schema.idl"
    with { generator: { module: "lib:gen", options: { verbose: false } } };

export fn run() with Stdout {
    println(greeting());
}
"#,
    );
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    let run = || {
        wado_in(&app)
            .env("WADO_ROOT", &cache)
            .args(["run", "src/main.wado"])
            .assert()
            .success()
            .stdout(predicate::str::contains("hello from the pinned greet"))
    };
    run().stderr(predicate::str::contains("warning: refreshed"));
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    let build_dependencies = lock
        .split_once("[[build-dependency]]")
        .map(|(_, rest)| rest)
        .unwrap_or_else(|| panic!("no build-dependency pins:\n{lock}"));
    for id in [git_lock_id(&gen_url, None), git_lock_id(&greet_url, None)] {
        assert!(
            build_dependencies.contains(&format!("id = \"{id}\"")),
            "{lock}"
        );
    }

    commit_greeting(&root.join("greet"), "hello from a later greet");
    fs::remove_dir_all(app.join("build")).unwrap();
    run().stderr(predicate::str::contains("warning").not());

    let wado = |args: &[&str]| {
        wado_in(&app)
            .env("WADO_ROOT", &cache)
            .args(args)
            .assert()
            .success()
    };
    // The generator's own commit stays, so only what its imports bind to says
    // it must compile again.
    wado(&["update"]);
    wado(&["fetch"]);
    wado(&["run", "src/main.wado"])
        .stdout(predicate::str::contains("hello from a later greet"))
        .stderr(predicate::str::contains("warning").not());
}

/// A generator compiled against what the lock pins is compiled again once the
/// lock pins another commit, though none of its own sources changed.
#[test]
fn a_generator_follows_the_lock_moving_what_it_imports() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");
    let greet_url = greet_repository(root, "hello from the first greet");
    let app = root.join("app");
    write_app(
        &app,
        &format!("[dependencies]\n\"lib:greet\" = {{ git = \"{greet_url}\", ref = \"main\" }}\n"),
        r#"use { println, Stdout } from "core:cli";
use { greeting } from "./schema.idl"
    with { generator: { module: "./generator.wado" } };

export fn run() with Stdout {
    println(greeting());
}
"#,
    );
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    fs::write(
        app.join("src/generator.wado"),
        r#"use { Request, Response, OutputFile, Error } from "core:kiln";
use { hello } from "lib:greet";

export fn generate(req: Request) -> Result<Response, Error> {
    return Result::Ok(Response {
        files: [OutputFile {
            path: "greeting.wado",
            content: `${req.origin().header()}pub fn greeting() -> String { return "${hello()}"; }`,
            is_entry: true,
        }],
    });
}
"#,
    )
    .unwrap();
    let wado = |args: &[&str]| {
        wado_in(&app)
            .env("WADO_ROOT", &cache)
            .args(args)
            .assert()
            .success()
    };
    wado(&["run", "src/main.wado"]).stdout(predicate::str::contains("hello from the first greet"));

    commit_greeting(&root.join("greet"), "hello from a later greet");
    wado(&["update"]);
    wado(&["run", "src/main.wado"]).stdout(predicate::str::contains("hello from a later greet"));
}

/// A build in no package has no lock, so it resolves a dependency's git
/// generator, and what that depends on, afresh, as it does the dependency's
/// own `[dependencies]`.
#[test]
fn a_build_in_no_package_resolves_a_dependency_git_generator() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let greet_url = greet_repository(root, "hello from greet");
    let gen_url = git_generator(root, &greet_url);
    write_package(
        &root.join("lib"),
        "lib",
        &format!(
            "lib = \"src/lib.wado\"\n\n\
             [build-dependencies]\n\"lib:gen\" = {{ git = \"{gen_url}\", ref = \"main\" }}\n"
        ),
        "lib.wado",
        r#"use { greeting } from "./schema.idl"
    with { generator: { module: "lib:gen", options: { verbose: false } } };

pub fn hello() -> String {
    return greeting();
}
"#,
    );
    fs::write(root.join("lib/src/schema.idl"), "anything\n").unwrap();
    let script = root.join("script");
    fs::create_dir_all(&script).unwrap();
    fs::write(
        script.join("main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { hello } from "lib:lib" with { path: "../lib" };

export fn run() with Stdout {
    println(hello());
}
"#,
    )
    .unwrap();
    wado_in(&script)
        .env("WADO_ROOT", root.join("wado-cache"))
        .args(["run", "main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from greet"));
}

/// `wado update` pins what a build reaches, a dependency's generator among
/// it, so a build after it changes nothing, and neither does it again.
#[test]
fn an_update_pins_what_a_build_reaches() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let greet_url = greet_repository(root, "hello from greet");
    let gen_url = git_generator(root, &greet_url);
    write_package(
        &root.join("lib"),
        "lib",
        &format!(
            "lib = \"src/lib.wado\"\n\n\
             [build-dependencies]\n\"lib:gen\" = {{ git = \"{gen_url}\", ref = \"main\" }}\n"
        ),
        "lib.wado",
        r#"use { greeting } from "./schema.idl"
    with { generator: { module: "lib:gen", options: { verbose: false } } };

pub fn hello() -> String {
    return greeting();
}
"#,
    );
    fs::write(root.join("lib/src/schema.idl"), "anything\n").unwrap();
    let app = root.join("app");
    write_app(
        &app,
        "[dependencies]\n\"lib:lib\" = { path = \"../lib\" }\n",
        r#"use { println, Stdout } from "core:cli";
use { hello } from "lib:lib";

export fn run() with Stdout {
    println(hello());
}
"#,
    );
    let wado = |args: &[&str]| {
        wado_in(&app)
            .env("WADO_ROOT", root.join("wado-cache"))
            .args(args)
            .assert()
            .success()
    };
    wado(&["update"]);
    wado(&["run", "--locked", "src/main.wado"])
        .stdout(predicate::str::contains("hello from greet"));
    wado(&["update", "--locked"]);
    // Offline, the generator only a build reaches keeps its pin.
    wado(&["update", "--locked", "--offline"]);

    // A fetch takes that generator too, so a frozen build from a fresh cache
    // needs nothing more.
    let fresh = root.join("fresh-cache");
    wado_in(&app)
        .env("WADO_ROOT", &fresh)
        .arg("fetch")
        .assert()
        .success();
    fs::remove_dir_all(app.join("build")).unwrap();
    wado_in(&app)
        .env("WADO_ROOT", &fresh)
        .args(["run", "--frozen", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from greet"));
}

/// A generator's own clause naming a git generator its package declares is
/// pinned by the consumer's lock, as a dependency's clause is: the generator's
/// package gets no lock of its own.
#[test]
fn a_nested_git_generator_is_pinned_by_the_consumers_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let greet_url = greet_repository(root, "hello from greet");
    let gen_url = git_generator(root, &greet_url);
    let outer = root.join("outer");
    write_package(
        &outer,
        "outer",
        &format!(
            "\n[world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n\n\
             [build-dependencies]\n\"lib:gen\" = {{ git = \"{gen_url}\", ref = \"main\" }}\n"
        ),
        "generator.wado",
        r#"use { Error, OutputFile, Request, Response } from "core:kiln";
use { greeting } from "./schema.idl"
    with { generator: { module: "lib:gen", options: { verbose: false } } };

export fn generate(req: Request) -> Result<Response, Error> {
    return Result::Ok(Response {
        files: [OutputFile {
            path: "shout.wado",
            content: `${req.origin().header()}pub fn shout() -> String { return "${greeting()}!"; }`,
            is_entry: true,
        }],
    });
}
"#,
    );
    fs::write(outer.join("src/schema.idl"), "anything\n").unwrap();
    let app = root.join("app");
    write_app(
        &app,
        "[build-dependencies]\n\"lib:outer\" = { path = \"../outer\" }\n",
        r#"use { println, Stdout } from "core:cli";
use { shout } from "./model.spec"
    with { generator: { module: "lib:outer" } };

export fn run() with Stdout {
    println(shout());
}
"#,
    );
    fs::write(app.join("src/model.spec"), "anything\n").unwrap();
    wado_in(&app)
        .env("WADO_ROOT", root.join("wado-cache"))
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from greet!"));
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(
        lock.contains(&format!("id = \"{}\"", git_lock_id(&gen_url, None))),
        "{lock}"
    );
    assert!(!outer.join("wado.lock").exists());
}

/// The lock section a route's pin of `greet` is in.
#[derive(Clone, Copy, Debug)]
enum Section {
    Package,
    BuildDependency,
}

/// Every route a build reaches a git package by keeps one guarantee: the
/// consumer's lock pins it, in the graph the route is in, and no other lock is
/// written; a build keeps that commit while the repository moves on; and
/// `wado update` takes the commit its `ref` names now. Each route builds `app`
/// under `root`, which prints what the `greet` at the URL it is given says.
#[test]
fn every_route_to_a_package_is_pinned_by_the_consumers_lock() {
    type Route = fn(&Path, &str) -> PathBuf;
    let routes: [(&str, Route, Section); 8] = [
        (
            "a manifest dependency",
            |root, url| {
                let app = root.join("app");
                write_app(
                    &app,
                    &format!(
                        "[dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"main\" }}\n"
                    ),
                    &printing_hello_of("lib:greet"),
                );
                app
            },
            Section::Package,
        ),
        (
            "a path dependency's dependency",
            |root, url| {
                greet_through_mid(root, url);
                let app = root.join("app");
                write_app(
                    &app,
                    "[dependencies]\n\"lib:mid\" = { path = \"../mid\" }\n",
                    &printing_hello_of("lib:mid"),
                );
                app
            },
            Section::Package,
        ),
        (
            "an undeclared package's dependency",
            |root, url| {
                greet_through_mid(root, url);
                write_inline(root, "hello");
                let app = root.join("app");
                write_app(&app, "", &printing_hello_of("./inline.wado"));
                app
            },
            Section::Package,
        ),
        (
            "an inline git source",
            |root, url| {
                let app = root.join("app");
                write_app(
                    &app,
                    "",
                    &printing_hello(&format!(
                        "use {{ hello }} from \"lib:greet\" with {{ git: \"{url}\", ref: \"main\" }};"
                    )),
                );
                app
            },
            Section::Package,
        ),
        (
            "a git generator's dependency",
            |root, url| {
                let gen_url = git_generator(root, url);
                consumer_of_generator(
                    root,
                    &format!(
                        "[build-dependencies]\n\"lib:gen\" = {{ git = \"{gen_url}\", ref = \"main\" }}\n"
                    ),
                    "module: \"lib:gen\", options: { verbose: false }",
                )
            },
            Section::BuildDependency,
        ),
        (
            "a path generator's dependency",
            |root, url| {
                write_package(
                    &root.join("mid"),
                    "outer",
                    &format!(
                        "\n[world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n\n\
                     [dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"main\" }}\n"
                    ),
                    "generator.wado",
                    &greeting_generator("use { hello } from \"lib:greet\";"),
                );
                consumer_of_generator(
                    root,
                    "[build-dependencies]\n\"lib:mid\" = { path = \"../mid\" }\n",
                    "module: \"lib:mid\"",
                )
            },
            Section::Package,
        ),
        (
            "an inline git source of a generator",
            |root, url| {
                let app = consumer_of_generator(root, "", "module: \"./generator.wado\"");
                fs::write(
                app.join("src/generator.wado"),
                greeting_generator(&format!(
                    "use {{ hello }} from \"lib:greet\" with {{ git: \"{url}\", ref: \"main\" }};"
                )),
            )
            .unwrap();
                app
            },
            Section::Package,
        ),
        (
            "a git generator's inline git source's dependency",
            |root, url| {
                greet_through_mid(root, url);
                let mid_url = commit_repository(&root.join("mid"));
                let generator = root.join("gen");
                write_package(
                    &generator,
                    "gen",
                    "\n[world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n",
                    "generator.wado",
                    &greeting_generator(&format!(
                        "use {{ hello }} from \"lib:mid\" with {{ git: \"{mid_url}\", ref: \"main\" }};"
                    )),
                );
                let gen_url = commit_repository(&generator);
                consumer_of_generator(
                    root,
                    &format!(
                        "[build-dependencies]\n\"lib:gen\" = {{ git = \"{gen_url}\", ref = \"main\" }}\n"
                    ),
                    "module: \"lib:gen\"",
                )
            },
            Section::BuildDependency,
        ),
    ];
    for (route, build, section) in routes {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let url = greet_repository(root, "hello from greet");
        let app = build(root, &url);
        let wado = |args: &[&str], says: &str| {
            wado_in(&app)
                .env("WADO_ROOT", root.join("wado-cache"))
                .args(args)
                .assert()
                .success()
                .stdout(predicate::str::contains(says));
        };
        wado(&["run", "src/main.wado"], "hello from greet");
        let lock = fs::read_to_string(app.join("wado.lock"))
            .unwrap_or_else(|e| panic!("{route}: no lock: {e}"));
        let header = match section {
            Section::Package => "[[package]]",
            Section::BuildDependency => "[[build-dependency]]",
        };
        let id = format!("id = \"{}\"", git_lock_id(&url, None));
        assert!(
            lock.split("\n\n")
                .any(|entry| entry.starts_with(header) && entry.contains(&id)),
            "{route}: no {header} pin of greet:\n{lock}"
        );
        assert!(!root.join("mid/wado.lock").exists(), "{route}");

        commit_greeting(&root.join("greet"), "hello from a later greet");
        wado(&["run", "src/main.wado"], "hello from greet");
        wado(&["update"], "");
        wado(&["run", "src/main.wado"], "hello from a later greet");
    }
}

/// An inline source moved into `[dependencies]` at the same `ref` keeps its
/// pin through an offline update, which could not take the ref afresh.
#[test]
fn an_offline_update_keeps_the_pin_of_an_inline_source_now_declared() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let url = greet_repository(root, "hello from greet");
    let app = root.join("app");
    write_app(
        &app,
        "",
        &printing_hello(&format!(
            "use {{ hello }} from \"lib:greet\" with {{ git: \"{url}\", ref: \"main\" }};"
        )),
    );
    let wado = |args: &[&str]| {
        wado_in(&app)
            .env("WADO_ROOT", root.join("wado-cache"))
            .args(args)
            .assert()
    };
    wado(&["run", "src/main.wado"])
        .success()
        .stdout(predicate::str::contains("hello from greet"));

    write_greeter(&app, &format!("{{ git = \"{url}\", ref = \"main\" }}"));
    wado(&["update", "--offline"]).success();
    wado(&["run", "--frozen", "src/main.wado"])
        .success()
        .stdout(predicate::str::contains("hello from greet"));
}

/// A manifest dependency and an inline source naming one package by two
/// `ref`s are an error, though both name one commit.
#[test]
fn a_manifest_ref_and_an_inline_ref_to_one_commit_are_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let url = greet_repository(root, "hello from greet");
    git(&root.join("greet"), &["tag", "v1"]);
    let app = root.join("app");
    write_app(
        &app,
        &format!("[dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"main\" }}\n"),
        &printing_hello(&format!(
            "use {{ hello }} from \"lib:greet\";\n\
             use {{ hello as again }} from \"lib:other\" with {{ git: \"{url}\", ref: \"v1\" }};"
        )),
    );
    wado_in(&app)
        .env("WADO_ROOT", root.join("wado-cache"))
        .args(["run", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("one build takes one version"));
}

/// A file in no package has no lock, yet its build takes one pin of a
/// package all the same: two refs of one commit do not agree.
#[test]
fn two_inline_refs_to_one_commit_in_no_package_are_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let url = greet_repository(root, "hello from greet");
    git(&root.join("greet"), &["tag", "v1"]);
    let script = root.join("script");
    fs::create_dir_all(&script).unwrap();
    fs::write(
        script.join("main.wado"),
        printing_hello(&format!(
            "use {{ hello }} from \"lib:greet\" with {{ git: \"{url}\", ref: \"main\" }};\n\
             use {{ hello as again }} from \"lib:other\" with {{ git: \"{url}\", ref: \"v1\" }};"
        )),
    )
    .unwrap();
    wado_in(&script)
        .env("WADO_ROOT", root.join("wado-cache"))
        .args(["run", "main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("one build takes one version"));
}

/// A library package `acme:mid` under `root` whose `hello` is greet's, the
/// `greet` at `url`.
fn greet_through_mid(root: &Path, url: &str) {
    write_package(
        &root.join("mid"),
        "mid",
        &format!(
            "lib = \"src/lib.wado\"\n\n\
             [dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"main\" }}\n"
        ),
        "lib.wado",
        "use { hello as greet } from \"lib:greet\";\npub fn hello() -> String { return greet(); }\n",
    );
}

/// A generator whose one output's `greeting` says what the `hello` its
/// `import` brings in does.
fn greeting_generator(import: &str) -> String {
    format!(
        r#"use {{ Request, Response, OutputFile, Error }} from "core:kiln";
{import}

export fn generate(req: Request) -> Result<Response, Error> {{
    return Result::Ok(Response {{
        files: [OutputFile {{
            path: "greeting.wado",
            content: `${{req.origin().header()}}pub fn greeting() -> String {{ return "${{hello()}}"; }}`,
            is_entry: true,
        }}],
    }});
}}
"#
    )
}

#[test]
fn a_path_generator_runs_as_each_consumer_s_lock_pins_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let url = greet_repository(root, "hello from the first commit");
    run_two_locks_through_mid(
        root,
        &format!("[dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"main\" }}\n"),
        "use { hello } from \"lib:greet\";",
    )
    .success();
}

/// A path generator's own clause writes into each consumer's tree, never the
/// generator's package, so two consumers pinning what that clause's generator
/// depends on apart each get their own output.
#[test]
fn a_path_generator_s_own_clause_writes_into_each_consumer() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let url = greet_repository(root, "hello from the first commit");
    let gen_url = git_generator(root, &url);
    run_two_locks_through_mid(
        root,
        &format!("[build-dependencies]\n\"lib:gen\" = {{ git = \"{gen_url}\", ref = \"main\" }}\n"),
        "use { greeting as hello } from \"./schema.idl\" \
         with { generator: { module: \"lib:gen\", options: { verbose: false } } };",
    )
    .success();
    assert!(!root.join("mid/build/kiln").exists());
}

/// Test two packages, each on its own, whose locks pin `root`'s greet at
/// different commits and whose tests check what the path generator `mid`,
/// reaching greet, makes; then the one run over both. `mid`'s manifest ends in
/// `tables`, and `import` brings in a `hello` saying what greet's does.
fn run_two_locks_through_mid(
    root: &Path,
    tables: &str,
    import: &str,
) -> assert_cmd::assert::Assert {
    let mid = root.join("mid");
    write_package(
        &mid,
        "mid",
        &format!("\n[world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n\n{tables}"),
        "generator.wado",
        &greeting_generator(import),
    );
    fs::write(mid.join("src/schema.idl"), "anything\n").unwrap();
    let consumer = |name: &str, says: &str| {
        let app = root.join("apps").join(name);
        write_package(
            &app,
            name,
            "\n[build-dependencies]\n\"lib:mid\" = { path = \"../../mid\" }\n",
            "greeting_test.wado",
            &format!(
                "use {{ greeting }} from \"./schema.idl\" \
                 with {{ generator: {{ module: \"lib:mid\" }} }};\n\
                 test {{ assert greeting() == \"{says}\"; }}\n"
            ),
        );
        fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
        wado_in(&app)
            .env("WADO_ROOT", root.join("wado-cache"))
            .arg("test")
            .assert()
            .success();
    };
    consumer("one", "hello from the first commit");
    commit_greeting(&root.join("greet"), "hello from the second commit");
    consumer("two", "hello from the second commit");

    wado_in(&root.join("apps"))
        .env("WADO_ROOT", root.join("wado-cache"))
        .arg("test")
        .assert()
}

/// A package `app` under `root`, its manifest ending in `tables`, printing the
/// `greeting` the generator `generator` (the clause's fields) makes; its
/// directory.
fn consumer_of_generator(root: &Path, tables: &str, generator: &str) -> PathBuf {
    let app = root.join("app");
    write_app(
        &app,
        tables,
        &format!(
            r#"use {{ println, Stdout }} from "core:cli";
use {{ greeting }} from "./schema.idl" with {{ generator: {{ {generator} }} }};

export fn run() with Stdout {{
    println(greeting());
}}
"#
        ),
    );
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    app
}

/// A git repository under `root` holding `acme:gen`, a generator whose one
/// output says what `greet_url`'s `hello` does. The lock it ships pins nothing
/// a consumer takes. Answers its URL.
fn git_generator(root: &Path, greet_url: &str) -> String {
    let generator = root.join("gen");
    write_package(
        &generator,
        "gen",
        &format!(
            "\n[world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n\n\
             [dependencies]\n\"lib:greet\" = {{ git = \"{greet_url}\", ref = \"main\" }}\n"
        ),
        "generator.wado",
        r#"use { Request, Response, OutputFile, Error } from "core:kiln";
use { hello } from "lib:greet";

export struct Options {
    pub verbose: bool,
}

export fn generate(req: Request<Options>) -> Result<Response, Error> {
    let _ = req.options.verbose;
    return Result::Ok(Response {
        files: [OutputFile {
            path: "greeting.wado",
            content: `${req.origin().header()}pub fn greeting() -> String { return "${hello()}"; }`,
            is_entry: true,
        }],
    });
}
"#,
    );
    // A lock the repository ships pins nothing the consumer's build takes.
    fs::write(
        generator.join("wado.lock"),
        format!(
            "[[package]]\nid = \"{}\"\nversion = \"0.1.0\"\nurl = \"{greet_url}\"\n\
             resolved-ref = \"{}\"\nref = \"main\"\ndeps = []\n",
            git_lock_id(greet_url, None),
            "0".repeat(40)
        ),
    )
    .unwrap();
    commit_repository(&generator)
}

/// Make `dir` a git repository whose `main` holds what it holds now; its URL.
fn commit_repository(dir: &Path) -> String {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "init"]);
    format!("file://{}", dir.display())
}

/// A `greet` repository under `root` tagged at `v0.1.0` and `v0.2.0`, whose
/// `hello` returns its version; its URL.
fn tagged_greet_repository(root: &Path) -> String {
    let greet = root.join("greet");
    fs::create_dir_all(&greet).unwrap();
    git(&greet, &["init", "-q", "-b", "main"]);
    for version in ["0.1.0", "0.2.0"] {
        write_library(
            &greet,
            "greet",
            &format!("pub fn hello() -> String {{\n    return \"{version}\";\n}}\n"),
        );
        fs::write(
            greet.join("wado.toml"),
            format!(
                "[package]\nnamespace = \"acme\"\nname = \"greet\"\nversion = \"{version}\"\nlib = \"src/lib.wado\"\n"
            ),
        )
        .unwrap();
        git(&greet, &["add", "-A"]);
        git(&greet, &["commit", "-q", "-m", version]);
        git(&greet, &["tag", &format!("v{version}")]);
    }
    format!("file://{}", greet.display())
}

/// A package `dir` that takes `greet` as `requirement`, a manifest table's
/// inline value, and prints its `hello`.
fn write_greeter(dir: &Path, requirement: &str) {
    write_app(
        dir,
        &format!("[dependencies]\n\"lib:greet\" = {requirement}\n"),
        &printing_hello_of("lib:greet"),
    );
}

/// A `main.wado` that prints the `hello` of `specifier`.
fn printing_hello_of(specifier: &str) -> String {
    printing_hello(&format!("use {{ hello }} from \"{specifier}\";"))
}

/// A `main.wado` that prints the `hello` that `import` brings in.
fn printing_hello(import: &str) -> String {
    format!(
        "use {{ println, Stdout }} from \"core:cli\";\n{import}\n\
         export fn run() with Stdout {{ println(hello()); }}\n"
    )
}

/// `wado fetch` warms the cache for the commit the lock pins, which the next
/// build takes, not the one its branch has moved to since.
#[test]
fn fetch_takes_the_commit_the_lock_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let url = greet_repository(root, "hello from the locked commit");
    let locked_sha = head(&root.join("greet"));
    let app = root.join("app");
    write_greeter(&app, &format!("{{ git = \"{url}\", ref = \"main\" }}"));
    let wado = |command: &str| {
        wado_in(&app)
            .env("WADO_ROOT", root.join("wado-cache"))
            .arg(command)
            .assert()
            .success()
    };
    wado("update");
    commit_greeting(&root.join("greet"), "hello from a later commit");

    let fetched = wado("fetch");
    let stderr = String::from_utf8(fetched.get_output().stderr.clone()).unwrap();
    let worktree = stderr
        .lines()
        .find_map(|line| line.strip_prefix(&format!("Fetched {url}@")))
        .and_then(|rest| rest.split_once(" → "))
        .map(|(_, worktree)| worktree.to_string())
        .unwrap_or_else(|| panic!("{stderr}"));
    assert_eq!(head(Path::new(&worktree)), locked_sha);
}

/// A build resolves what its lock does not pin across every member of the
/// workspace, as `wado update` does, so the one version it locks meets the
/// other members too, not only the member the build starts from.
#[test]
fn a_members_build_resolves_for_the_whole_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let url = tagged_greet_repository(tmp.path());
    let workspace = tmp.path().join("ws");
    write_greeter(
        &workspace.join("a"),
        &format!("{{ git = \"{url}\", version = \"latest\" }}"),
    );
    write_greeter(
        &workspace.join("b"),
        &format!("{{ git = \"{url}\", version = \"=0.1.0\" }}"),
    );
    fs::write(
        workspace.join("wado-workspace.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n",
    )
    .unwrap();

    wado_in(&workspace.join("a"))
        .env("WADO_ROOT", tmp.path().join("wado-cache"))
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout("0.1.0\n");
}

/// `wado fetch` records in the lock what it resolved, so the build after it
/// takes what it fetched.
#[test]
fn fetch_pins_what_it_fetched() {
    let tmp = tempfile::tempdir().unwrap();
    let app = greet_consumer(tmp.path());
    wado_in(&app)
        .env("WADO_ROOT", tmp.path().join("wado-cache"))
        .arg("fetch")
        .assert()
        .success();
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(lock.contains(&head(&tmp.path().join("greet"))), "{lock}");
}

/// A lock pin the manifest has moved past is pinned again, not used.
#[test]
fn a_pin_the_manifest_moved_past_is_pinned_again() {
    let tmp = tempfile::tempdir().unwrap();
    let url = tagged_greet_repository(tmp.path());
    let app = tmp.path().join("app");
    let run = || {
        wado_in(&app)
            .env("WADO_ROOT", tmp.path().join("wado-cache"))
            .args(["run", "src/main.wado"])
            .assert()
            .success()
    };
    write_greeter(
        &app,
        &format!("{{ git = \"{url}\", version = \"=0.1.0\" }}"),
    );
    run().stdout("0.1.0\n");
    write_greeter(
        &app,
        &format!("{{ git = \"{url}\", version = \"=0.2.0\" }}"),
    );
    run()
        .stdout("0.2.0\n")
        .stderr(predicate::str::contains("again"));
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(lock.contains("version = \"0.2.0\""), "{lock}");
    assert!(!lock.contains("version = \"0.1.0\"\nurl"), "{lock}");
}

/// Two packages of one build declaring one git package at two refs are an
/// error naming both, however the lock pins it.
#[test]
fn two_refs_of_one_git_package_in_a_build_are_an_error() {
    two_refs_through_mid("\"lib:mid\" = { path = \"../mid\" }\n", "lib:mid");
}

/// As [`two_refs_of_one_git_package_in_a_build_are_an_error`], with `mid` a
/// package no manifest declares, which the build acquires after the walk.
#[test]
fn two_refs_of_one_git_package_through_an_undeclared_package_are_an_error() {
    two_refs_through_mid("", "./inline.wado");
}

/// An app taking `greet` at `v0.2.0` reaches it through `mid` as `specifier`,
/// its `[dependencies]` ending in `mid_dependency`. A build pins `greet`; `mid`
/// then moves to `v0.1.0`, which the next build refuses.
fn two_refs_through_mid(mid_dependency: &str, specifier: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let url = tagged_greet_repository(tmp.path());
    let mid = tmp.path().join("mid");
    write_library(&mid, "mid", "pub use { hello } from \"lib:greet\";\n");
    write_inline(tmp.path(), "hello");
    let mid_takes = |git_ref: &str| {
        fs::write(
            mid.join("wado.toml"),
            format!(
                "[package]\nnamespace = \"acme\"\nname = \"mid\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n\n\
                 [dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"{git_ref}\" }}\n"
            ),
        )
        .unwrap();
    };
    let app = tmp.path().join("app");
    write_app(
        &app,
        &format!(
            "[dependencies]\n\"lib:greet\" = {{ git = \"{url}\", ref = \"v0.2.0\" }}\n{mid_dependency}"
        ),
        &printing_hello_of(specifier),
    );
    let run = || {
        wado_in(&app)
            .env("WADO_ROOT", tmp.path().join("wado-cache"))
            .args(["run", "src/main.wado"])
            .assert()
    };
    mid_takes("v0.2.0");
    run().success().stdout("0.2.0\n");
    // The lock pins `greet` now, so no resolution compares the two.
    mid_takes("v0.1.0");
    run().failure().stderr(
        predicate::str::contains("v0.1.0")
            .and(predicate::str::contains("v0.2.0"))
            .and(predicate::str::contains("one package takes one pin")),
    );
}

/// A workspace file that cannot be read is an error naming it, never a
/// workspace taken to be absent.
#[test]
fn an_unreadable_workspace_file_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("wado-workspace.toml"), [0xff, 0xfe]).unwrap();
    wado_in(tmp.path()).arg("update").assert().failure().stderr(
        predicate::str::contains("wado-workspace.toml")
            .and(predicate::str::contains("panicked").not()),
    );
}

/// A query answers where the lock cannot be kept, and warns.
#[test]
fn a_query_answers_where_the_lock_cannot_be_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let app = greet_consumer(tmp.path());
    // A directory in the lock's place can be neither read nor written.
    fs::create_dir(app.join("wado.lock")).unwrap();
    wado_in(&app)
        .env("WADO_ROOT", tmp.path().join("wado-cache"))
        .args(["query", "diagnostics", "src/main.wado"])
        .assert()
        .success()
        .stderr(predicate::str::contains("warning:").and(predicate::str::contains("wado.lock")));
}

/// A monorepo git dependency: one repository holds several packages in
/// subdirectories, and `directory` selects which one. `update` reads the
/// subdirectory's `wado.toml`, `run` compiles that package's library into the
/// consumer.
#[test]
fn git_dependency_with_directory_selects_a_monorepo_subpackage() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");

    // A monorepo with two packages; only `packages/foo` is depended on.
    let repo = root.join("monorepo");
    for (dir, name, ret) in [
        ("packages/foo", "foo", "from foo"),
        ("packages/bar", "bar", "from bar"),
    ] {
        fs::create_dir_all(repo.join(dir).join("src")).unwrap();
        fs::write(
            repo.join(dir).join("wado.toml"),
            format!("[package]\nnamespace = \"org\"\nname = \"{name}\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n"),
        )
        .unwrap();
        fs::write(
            repo.join(dir).join("src/lib.wado"),
            format!("export fn hello() -> String {{\n    return \"{ret}\";\n}}\n"),
        )
        .unwrap();
    }
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "monorepo"]);
    let url = format!("file://{}", repo.display());

    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
             [dependencies]\n\
             \"org:foo\" = {{ git = \"{url}\", ref = \"main\", directory = \"packages/foo\" }}\n"
        ),
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { hello } from \"org:foo\";\n\n\
         export fn run() with Stdout {\n    println(hello());\n}\n",
    )
    .unwrap();

    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .arg("update")
        .assert()
        .success();

    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("from foo"))
        .stdout(predicate::str::contains("from bar").not());
}

/// A git dependency gets the submodules inside its package and inside every
/// package it reaches by `path`, and no other: a monorepo's vendored test suites
/// are not its source, and checking out test262's paths fails on Windows.
#[cfg(unix)]
#[test]
fn git_dependency_materializes_the_submodules_its_packages_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");

    // A throwaway global git config allowing local (`file`) submodule transport,
    // which git blocks by default. Scoped to this test's processes via
    // GIT_CONFIG_GLOBAL, so the production default stays secure.
    let gitconfig = root.join("gitconfig");
    fs::write(&gitconfig, "[protocol \"file\"]\n\tallow = always\n").unwrap();
    let cfg = |cmd: &mut Command| {
        cmd.env("GIT_CONFIG_GLOBAL", &gitconfig)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t");
    };
    let git_cfg = |dir: &Path, args: &[&str]| {
        let mut c = Command::new("git");
        c.current_dir(dir).args(args);
        cfg(&mut c);
        assert!(c.status().unwrap().success(), "git {args:?} failed");
    };

    // The submodule repository carries a marker file.
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    git_cfg(&sub, &["init", "-q", "-b", "main"]);
    fs::write(sub.join("token.txt"), "SUBTOKEN\n").unwrap();
    git_cfg(&sub, &["add", "-A"]);
    git_cfg(&sub, &["commit", "-q", "-m", "sub"]);

    let package = |dir: &Path, name: &str, deps: &str| {
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("wado.toml"),
            format!(
                "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"0.1.0\"\n\
                 lib = \"src/lib.wado\"\n\n{deps}"
            ),
        )
        .unwrap();
        fs::write(
            dir.join("src/lib.wado"),
            "export fn hello() -> String { return \"hi\"; }\n",
        )
        .unwrap();
    };
    let sub_url = format!("file://{}", sub.display());

    // `shared` is a package of its own repository, holding a submodule, and so
    // is each package below it.
    let shared = root.join("shared");
    fs::create_dir_all(&shared).unwrap();
    git_cfg(&shared, &["init", "-q", "-b", "main"]);
    package(&shared, "shared", "");
    git_cfg(&shared, &["submodule", "add", &sub_url, "vendor/reached"]);
    for name in ["inner", "outer", "remote"] {
        package(&shared.join("pkgs").join(name), name, "");
        let deep = format!("pkgs/{name}/vendor/deep");
        git_cfg(&shared, &["submodule", "add", &sub_url, &deep]);
    }
    git_cfg(&shared, &["add", "-A"]);
    git_cfg(&shared, &["commit", "-q", "-m", "shared"]);

    // A monorepo holding `shared` thrice as a submodule. `greet` holds a
    // submodule, reaches the root of `whole`, `inner` inside `pkgs/shared`,
    // whose own other submodule stays out, and `outer` inside `pkgs/far`. It
    // reaches `extra` by a path whose `..` folds by text. A last submodule sits
    // outside them all. `greet` also reaches `remote` as a git dependency of
    // its own, which `wado fetch` prepares as it does `greet`.
    let mono = root.join("mono");
    fs::create_dir_all(&mono).unwrap();
    git_cfg(&mono, &["init", "-q", "-b", "main"]);
    let shared_url = format!("file://{}", shared.display());
    package(
        &mono.join("pkgs/greet"),
        "greet",
        &format!(
            "[dependencies]\n\"lib:inner\" = {{ path = \"../shared/pkgs/inner\" }}\n\
             \"lib:shared\" = {{ path = \"../whole\" }}\n\
             \"lib:extra\" = {{ path = \"src/../../../real/extra\" }}\n\
             \"lib:outer\" = {{ path = \"../far/pkgs/outer\" }}\n\
             \"lib:remote\" = {{ git = \"{shared_url}\", ref = \"main\", directory = \"pkgs/remote\" }}\n"
        ),
    );
    package(&mono.join("real/extra"), "extra", "");
    for (url, path) in [
        (&sub_url, "pkgs/greet/vendor/own"),
        (&sub_url, "real/extra/vendor/x"),
        (&shared_url, "pkgs/shared"),
        (&shared_url, "pkgs/whole"),
        (&shared_url, "pkgs/far"),
        (&sub_url, "vendor/other"),
    ] {
        git_cfg(&mono, &["submodule", "add", url, path]);
    }
    git_cfg(&mono, &["add", "-A"]);
    git_cfg(&mono, &["commit", "-q", "-m", "mono with submodules"]);
    let url = format!("file://{}", mono.display());

    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("wado.toml"),
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [dependencies]\n\
             \"lib:greet\" = {{ git = \"{url}\", ref = \"main\", directory = \"pkgs/greet\" }}\n"
        ),
    )
    .unwrap();

    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .arg("update")
        .assert()
        .success();
    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .arg("fetch")
        .assert()
        .success();

    let worktree_of = |url: &str| {
        let worktrees = cache
            .join(wado_manifest::cache::git_repo_relative(url).unwrap())
            .join(".worktrees");
        fs::read_dir(&worktrees)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.join(".git").is_file())
            .expect("a worktree exists")
    };
    let entry = worktree_of(&url);
    let checked_out = |path: &str| entry.join(path).join("token.txt").is_file();
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(lock.contains("directory = \"pkgs/remote\""), "{lock}");
    let remote = worktree_of(&shared_url);
    assert!(remote.join("pkgs/remote/vendor/deep/token.txt").is_file());
    assert!(!remote.join("vendor/reached/token.txt").is_file());
    assert!(checked_out("pkgs/greet/vendor/own"));
    assert!(checked_out("pkgs/shared/pkgs/inner/vendor/deep"));
    assert!(checked_out("real/extra/vendor/x"));
    assert!(checked_out("pkgs/far/pkgs/outer/vendor/deep"));
    assert!(checked_out("pkgs/whole/vendor/reached"));
    assert!(!checked_out("pkgs/shared/vendor/reached"));
    assert!(!checked_out("vendor/other"));

    // A run interrupted after cloning a submodule and before checking it out
    // leaves only its `.git` and no package marker. The next run finishes it,
    // on the path to a package and inside one alike.
    let leave_only_git = |path: &str| {
        for e in fs::read_dir(entry.join(path)).unwrap().map(Result::unwrap) {
            if e.file_name() != ".git" {
                let p = e.path();
                if p.is_dir() {
                    fs::remove_dir_all(p)
                } else {
                    fs::remove_file(p)
                }
                .unwrap();
            }
        }
    };
    leave_only_git("pkgs/far");
    leave_only_git("pkgs/greet/vendor/own");
    fs::remove_dir_all(format!("{}.packages", entry.display())).unwrap();
    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .arg("fetch")
        .assert()
        .success();
    assert!(checked_out("pkgs/far/pkgs/outer/vendor/deep"));
    assert!(checked_out("pkgs/greet/vendor/own"));

    // Offline, a submodule the clone lacks is refused rather than cloned, though
    // the user's configuration lets git reach its remote.
    let own = entry.join("pkgs/greet/vendor/own");
    let git_dir = Command::new("git")
        .current_dir(&entry)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .unwrap();
    let git_dir = PathBuf::from(String::from_utf8(git_dir.stdout).unwrap().trim());
    fs::remove_dir_all(git_dir.join("modules/pkgs/greet/vendor/own")).unwrap();
    fs::remove_dir_all(&own).unwrap();
    fs::create_dir(&own).unwrap();
    fs::remove_dir_all(format!("{}.packages", entry.display())).unwrap();
    let fetch = |flags: &[&str]| {
        wado_in(&app)
            .env("WADO_ROOT", &cache)
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .arg("fetch")
            .args(flags)
            .assert()
    };
    fetch(&["--offline"]).failure();
    assert!(!checked_out("pkgs/greet/vendor/own"));
    fetch(&[]).success();
    assert!(checked_out("pkgs/greet/vendor/own"));
}

/// An inline `directory` is held to the rule a manifest's is: one climbing out
/// of the repository is refused before anything is fetched.
#[test]
fn inline_git_directory_outside_the_repository_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let script_dir = tmp.path().join("script");
    fs::create_dir_all(&script_dir).unwrap();
    fs::write(
        script_dir.join("main.wado"),
        "use { hello } from \"lib:greet\" with { git: \"file:///nowhere\", ref: \"main\", directory: \"../up\" };\n\n\
         export fn run() {\n    hello();\n}\n",
    )
    .unwrap();

    wado_in(&script_dir)
        .env("WADO_ROOT", tmp.path().join("wado-cache"))
        .args(["run", "main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "must name a directory inside the repository",
        ));
}

/// A single-file script (no `wado.toml`) pins a git source inline on the `use`
/// clause. `wado run <file>` resolves the ref, materializes the worktree, and
/// compiles the git-sourced library into the script.
#[test]
fn inline_git_source_in_a_single_file_script() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");

    let greet = root.join("greet");
    fs::create_dir_all(greet.join("src")).unwrap();
    fs::write(
        greet.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"greet\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    fs::write(
        greet.join("src/lib.wado"),
        "export fn hello() -> String {\n    return \"hello from inline git\";\n}\n",
    )
    .unwrap();
    git(&greet, &["init", "-q", "-b", "main"]);
    git(&greet, &["add", "-A"]);
    git(&greet, &["commit", "-q", "-m", "init"]);
    let url = format!("file://{}", greet.display());

    // A bare script with no manifest, pinning the git source inline.
    let script_dir = root.join("script");
    fs::create_dir_all(&script_dir).unwrap();
    fs::write(
        script_dir.join("main.wado"),
        format!(
            "use {{ println, Stdout }} from \"core:cli\";\n\
             use {{ hello }} from \"lib:greet\" with {{ git: \"{url}\", ref: \"main\" }};\n\n\
             export fn run() with Stdout {{\n    println(hello());\n}}\n"
        ),
    )
    .unwrap();

    wado_in(&script_dir)
        .env("WADO_ROOT", &cache)
        .args(["run", "main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from inline git"));
}

/// An inline git source's own git dependency is materialized, as a declared
/// one's is.
#[test]
fn an_inline_git_sources_git_dependency_is_materialized() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");
    let repo = |dir: &Path, manifest: &str, lib: &str| {
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("wado.toml"), manifest).unwrap();
        fs::write(dir.join("src/lib.wado"), lib).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
    };
    let commit = |dir: &Path| {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "init"]);
    };

    let greet = root.join("greet");
    repo(
        &greet,
        "[package]\nnamespace = \"acme\"\nname = \"greet\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
        "pub fn hello() -> String {\n    return \"hello through inline mid\";\n}\n",
    );
    commit(&greet);
    let mid = root.join("mid");
    repo(
        &mid,
        &format!(
            "[package]\nnamespace = \"acme\"\nname = \"mid\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n\n\
             [dependencies]\n\"lib:greet\" = {{ git = \"file://{}\", ref = \"main\" }}\n",
            greet.display()
        ),
        "use { hello } from \"lib:greet\";\npub fn mid() -> String { return hello(); }\n",
    );
    wado_in(&mid)
        .env("WADO_ROOT", &cache)
        .arg("update")
        .assert()
        .success();
    commit(&mid);

    let script_dir = root.join("script");
    fs::create_dir_all(&script_dir).unwrap();
    fs::write(
        script_dir.join("main.wado"),
        format!(
            "use {{ println, Stdout }} from \"core:cli\";\n\
             use {{ mid }} from \"lib:mid\" with {{ git: \"file://{}\", ref: \"main\" }};\n\n\
             export fn run() with Stdout {{\n    println(mid());\n}}\n",
            mid.display()
        ),
    )
    .unwrap();
    // A fresh cache, so nothing `update` materialized for `mid` is warm.
    let cold = root.join("cold-cache");
    wado_in(&script_dir)
        .env("WADO_ROOT", &cold)
        .args(["run", "main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello through inline mid"))
        .stderr(predicate::str::contains("with no wado.lock to pin them"));
}

/// Checking a package reads each member's inline sources as a file of its own:
/// a member ending in `__DATA__` hides nothing in the next one.
#[test]
fn inline_git_source_in_a_package_member_after_a_data_section() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");

    let greet = root.join("greet");
    fs::create_dir_all(greet.join("src")).unwrap();
    fs::write(
        greet.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"greet\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    fs::write(
        greet.join("src/lib.wado"),
        "export fn hello() -> String {\n    return \"hello\";\n}\n",
    )
    .unwrap();
    git(&greet, &["init", "-q", "-b", "main"]);
    git(&greet, &["add", "-A"]);
    git(&greet, &["commit", "-q", "-m", "init"]);
    let url = format!("file://{}", greet.display());

    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nname = \"app\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\nlib = \"lib.wado\"\n",
    )
    .unwrap();
    fs::write(
        app.join("a_test.wado"),
        "test { assert #data.len() > 0; }\n\n__DATA__\nsome data\n",
    )
    .unwrap();
    fs::write(
        app.join("lib.wado"),
        format!(
            "use {{ hello }} from \"lib:greet\" with {{ git: \"{url}\", ref: \"main\" }};\n\n\
             pub fn greeting() -> String {{\n    return hello();\n}}\n"
        ),
    )
    .unwrap();

    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .arg("check")
        .assert()
        .success();
}

/// A world entry in another package's directory is built for the package
/// declaring it, under that package's lock, not the other package's.
#[test]
fn an_entry_in_another_package_updates_under_the_declaring_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let greet = root.join("greet");
    fs::create_dir_all(greet.join("src")).unwrap();
    fs::write(
        greet.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"greet\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    fs::write(
        greet.join("src/lib.wado"),
        "export fn hello() -> i32 {\n    return 1;\n}\n",
    )
    .unwrap();
    git(&greet, &["init", "-q", "-b", "main"]);
    git(&greet, &["add", "-A"]);
    git(&greet, &["commit", "-q", "-m", "init"]);
    let shared = root.join("shared");
    fs::create_dir_all(&shared).unwrap();
    fs::write(
        shared.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"shared\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(shared.join("main.wado"), "export fn run() {}\n").unwrap();
    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("wado.toml"),
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [world]\n\"wasi:cli/command\" = \"../shared/main.wado\"\n\n\
             [dependencies]\n\"acme:greet\" = {{ git = \"file://{}\", ref = \"main\" }}\n",
            greet.display()
        ),
    )
    .unwrap();

    wado_in(&app)
        .env("WADO_ROOT", root.join("cache"))
        .arg("update")
        .assert()
        .success();
    assert!(!shared.join("wado.lock").exists());
}

/// Two members naming one inline git specifier at two refs take two commits of
/// one package, which one build cannot take both of.
#[test]
fn inline_git_specifier_at_two_refs_across_members_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (app, cache) = members_at_two_refs(tmp.path());
    wado_in(&app)
        .env("WADO_ROOT", &cache)
        .arg("check")
        .assert()
        .failure()
        .stderr(predicate::str::contains("one build takes one version"));
}

/// Each entry of a run writes the one lock, which pins one commit of a package,
/// so entries built apart still take one pin of it.
#[test]
fn inline_git_specifier_at_two_refs_across_entries_of_one_run_is_an_error() {
    for command in [&["update"][..], &["test"]] {
        let tmp = tempfile::tempdir().unwrap();
        let (app, cache) = members_at_two_refs(tmp.path());
        let lib = fs::read_to_string(app.join("lib.wado")).unwrap();
        fs::write(
            app.join("a_test.wado"),
            format!("{lib}\ntest {{ assert one() == 1; }}\n"),
        )
        .unwrap();
        wado_in(&app)
            .env("WADO_ROOT", &cache)
            .args(command)
            .assert()
            .failure()
            .stderr(predicate::str::contains("one build takes one version"));
    }
}

/// A package whose `lib.wado` takes `greet` at `v0.1.0` and whose
/// `b_test.wado` takes it at `v0.2.0`, and the cache to build it with.
fn members_at_two_refs(root: &Path) -> (PathBuf, PathBuf) {
    let cache = root.join("wado-cache");

    let greet = root.join("greet");
    fs::create_dir_all(greet.join("src")).unwrap();
    fs::write(
        greet.join("src/lib.wado"),
        "export fn hello() -> i32 {\n    return 1;\n}\n",
    )
    .unwrap();
    git(&greet, &["init", "-q", "-b", "main"]);
    for version in ["0.1.0", "0.2.0"] {
        fs::write(
            greet.join("wado.toml"),
            format!(
                "[package]\nnamespace = \"acme\"\nname = \"greet\"\nversion = \"{version}\"\nlib = \"src/lib.wado\"\n"
            ),
        )
        .unwrap();
        git(&greet, &["add", "-A"]);
        git(&greet, &["commit", "-q", "-m", version]);
        git(&greet, &["tag", &format!("v{version}")]);
    }
    let url = format!("file://{}", greet.display());

    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nname = \"app\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\nlib = \"lib.wado\"\n",
    )
    .unwrap();
    let member = |git_ref: &str, body: &str| {
        format!(
            "use {{ hello }} from \"lib:greet\" with {{ git: \"{url}\", ref: \"{git_ref}\" }};\n\n{body}"
        )
    };
    fs::write(
        app.join("lib.wado"),
        member("v0.1.0", "pub fn one() -> i32 {\n    return hello();\n}\n"),
    )
    .unwrap();
    fs::write(
        app.join("b_test.wado"),
        member("v0.2.0", "test { assert hello() == 1; }\n"),
    )
    .unwrap();
    (app, cache)
}
