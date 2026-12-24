//! `wado test --coverage`: the flags, the report files, and plans merged across
//! the test files that reach one module. What a region is lives in the e2e
//! fixtures (`coverage_*.wado`).

use std::fs;
use std::path::Path;

use predicates::prelude::*;
#[cfg(unix)]
use wado_host::sandbox;

use crate::common::wado_in;

/// A package whose two test files each run one of `lib.wado`'s functions.
fn write_package(root: &Path) {
    fs::write(
        root.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"cov\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        root.join("lib.wado"),
        "pub fn one() -> i32 {\n    return 1;\n}\n\npub fn two(x: i32) -> i32 {\n    if x > 0 {\n        return 2;\n    }\n    return 0;\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("one_test.wado"),
        "use { one } from \"./lib.wado\";\n\ntest \"one\" {\n    assert one() == 1;\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("two_test.wado"),
        "use { two } from \"./lib.wado\";\n\ntest \"two\" {\n    assert two(1) == 2;\n}\n",
    )
    .unwrap();
}

#[test]
fn plans_merge_across_test_files() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path());

    wado_in(tmp.path())
        .args(["test", "--coverage=lcov,json"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "coverage: lines 3/4 (75.0%), branches 1/2 (50.0%), functions 2/2 (100.0%)",
        ))
        .stdout(predicate::str::contains("  lib.wado "));

    let lcov = fs::read_to_string(tmp.path().join("build/coverage/lcov.info")).unwrap();
    assert!(lcov.contains("SF:lib.wado\n"), "{lcov}");
    assert!(lcov.contains("FNDA:1,one\n"), "{lcov}");
    assert!(lcov.contains("FNDA:1,two\n"), "{lcov}");
    assert!(lcov.contains("BRDA:6,0,1,0\n"), "{lcov}");
    assert!(lcov.contains("DA:9,0\n"), "{lcov}");

    let json: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(tmp.path().join("build/coverage/coverage.json")).unwrap(),
    )
    .unwrap();
    let lib = json["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["path"] == "lib.wado")
        .unwrap();
    assert_eq!(lib["uncovered_lines"], serde_json::json!([9]));
    let body_of_one = &lib["regions"][0];
    assert_eq!(body_of_one["function"], "one");
    assert_eq!(
        body_of_one["tests"],
        serde_json::json!(["./one_test.wado::one"])
    );
}

#[test]
fn a_module_tested_as_an_entry_and_imported_is_one_file() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("pkg/src");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir(tmp.path().join("elsewhere")).unwrap();
    fs::write(
        tmp.path().join("pkg/wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"cov\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        src.join("lib.wado"),
        "pub fn one() -> i32 {\n    return 1;\n}\n\ntest \"own\" {\n    assert one() == 1;\n}\n",
    )
    .unwrap();
    fs::write(
        src.join("lib_test.wado"),
        "use { one } from \"./lib.wado\";\n\ntest \"other\" {\n    assert one() == 1;\n}\n",
    )
    .unwrap();

    wado_in(&tmp.path().join("elsewhere"))
        .args(["test", "--coverage=lcov", "../pkg"])
        .assert()
        .success();
    let lcov = fs::read_to_string(tmp.path().join("elsewhere/build/coverage/lcov.info")).unwrap();
    let files: Vec<&str> = lcov
        .lines()
        .filter(|line| line.starts_with("SF:"))
        .collect();
    assert_eq!(files.len(), 2, "{lcov}");
}

#[test]
fn the_failure_recap_follows_the_coverage_summary() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path());
    fs::write(
        tmp.path().join("fail_test.wado"),
        "test \"fails\" {\n    assert 1 == 2;\n}\n",
    )
    .unwrap();

    wado_in(tmp.path())
        .args(["test", "--coverage"])
        .assert()
        .failure()
        .stdout(
            predicate::str::is_match(
                r"(?s)coverage: lines .*\ntest failures:\n    \./fail_test\.wado :: fails\n$",
            )
            .unwrap(),
        );
}

#[test]
fn tap_carries_the_summary_as_comments() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path());

    let out = wado_in(tmp.path())
        .args(["test", "--coverage", "--format", "tap"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("] coverage: lines 3/4"), "{out}");
    let not_tap: Vec<&str> = out
        .lines()
        .filter(|line| {
            !["TAP version", "1..", "ok ", "not ok ", "#", "    "]
                .iter()
                .any(|start| line.starts_with(start))
        })
        .collect();
    assert!(not_tap.is_empty(), "{not_tap:?}");
}

#[test]
fn a_baseline_holds_the_regions_left_unrun_exactly() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path());

    wado_in(tmp.path())
        .args(["test", "--coverage=baseline"])
        .assert()
        .success();
    let written = fs::read_to_string(tmp.path().join("build/coverage/baseline.json")).unwrap();
    let baseline: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(
        baseline,
        serde_json::json!({ "lib.wado": { "two": ["else 2", "rest 3"] } })
    );

    let path = tmp.path().join("baseline.json");
    fs::write(&path, &written).unwrap();
    wado_in(tmp.path())
        .args(["test", "--coverage", "--coverage-baseline", "baseline.json"])
        .assert()
        .success();

    fs::write(
        &path,
        r#"{ "lib.wado": { "one": ["fn 0"], "two": ["else 2"] } }"#,
    )
    .unwrap();
    wado_in(tmp.path())
        .args(["test", "--coverage", "--coverage-baseline", "baseline.json"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "not run, not in the baseline: lib.wado: two: rest 3",
        ))
        .stderr(predicate::str::contains(
            "run now, remove from the baseline: lib.wado: one: fn 0",
        ));
}

/// What a worker runs counts toward the test that started it, nested workers'
/// included: `doubled` runs in workers alone.
#[test]
fn a_worker_reports_what_it_ran() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"cov\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("work_test.wado"),
        "use { Worker, spawn } from \"core:worker\";\n\
         use { Message, Responder, decode, encode } from \"core:message\";\n\
         \n\
         fn doubled(request: Message) -> Message with (Worker, Responder) {\n\
         \x20   let n = decode::<i32>(&request).unwrap();\n\
         \x20   if n > 1 {\n\
         \x20       let inner = spawn(doubled).unwrap().request(encode(&(n - 1)).unwrap()).wait().unwrap();\n\
         \x20       return encode(&(decode::<i32>(&inner).unwrap() + 2)).unwrap();\n\
         \x20   }\n\
         \x20   return encode(&(n * 2)).unwrap();\n\
         }\n\
         \n\
         test \"doubles\" {\n\
         \x20   let answer = spawn(doubled).unwrap().request(encode(&3).unwrap()).wait().unwrap();\n\
         \x20   assert decode::<i32>(&answer) matches { Ok(6) };\n\
         }\n",
    )
    .unwrap();

    wado_in(tmp.path())
        .args(["test", "--coverage=lcov"])
        .assert()
        .success();

    let lcov = fs::read_to_string(tmp.path().join("build/coverage/lcov.info")).unwrap();
    assert!(lcov.contains("FNDA:3,doubled\n"), "{lcov}");
    assert!(lcov.contains("DA:7,2\n"), "{lcov}");
    assert!(lcov.contains("DA:10,1\n"), "{lcov}");
}

/// A worker reports each request's runs, not only what ran first.
#[test]
fn a_worker_reports_every_request() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"cov\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("each_test.wado"),
        "use { spawn } from \"core:worker\";\n\
         use { Message } from \"core:message\";\n\
         \n\
         fn echoed(request: Message) -> Message {\n\
         \x20   return move request;\n\
         }\n\
         \n\
         test \"echoes\" {\n\
         \x20   let worker = spawn(echoed).unwrap();\n\
         \x20   for let _i of 0..<3 {\n\
         \x20       let request = Message { bytes: [], buffers: [] };\n\
         \x20       assert worker.request(move request).wait() matches { Ok(_) };\n\
         \x20   }\n\
         }\n",
    )
    .unwrap();

    wado_in(tmp.path())
        .args(["test", "--coverage=lcov"])
        .assert()
        .success();

    let lcov = fs::read_to_string(tmp.path().join("build/coverage/lcov.info")).unwrap();
    assert!(lcov.contains("FNDA:3,echoed\n"), "{lcov}");
}

/// What a worker ran before a trap ended its request still counts.
#[test]
fn a_worker_reports_what_it_ran_before_a_trap() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"cov\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("trap_test.wado"),
        "use { spawn } from \"core:worker\";\n\
         use { Message, RequestError, encode } from \"core:message\";\n\
         \n\
         fn refused(request: Message) -> Message {\n\
         \x20   let reason = \"refused\";\n\
         \x20   panic(reason);\n\
         }\n\
         \n\
         test \"traps\" {\n\
         \x20   let answer = spawn(refused).unwrap().request(encode(&1).unwrap()).wait();\n\
         \x20   assert answer matches { Err(RequestError::Trapped(_)) };\n\
         }\n",
    )
    .unwrap();

    wado_in(tmp.path())
        .args(["test", "--coverage=lcov"])
        .assert()
        .success();

    let lcov = fs::read_to_string(tmp.path().join("build/coverage/lcov.info")).unwrap();
    assert!(lcov.contains("FNDA:1,refused\n"), "{lcov}");
    assert!(lcov.contains("DA:5,1\n"), "{lcov}");
}

/// What a worker ran counts though its test timed out while the worker waited
/// on the host: the test's record waits for the worker to end.
#[cfg(unix)]
#[test]
fn a_worker_reports_what_it_ran_before_its_test_timed_out() {
    if sandbox::availability() != sandbox::Availability::Available {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"cov\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        tmp.path().join("stall_test.wado"),
        "use { cmd, Process } from \"core:process\";\n\
         use { spawn } from \"core:worker\";\n\
         use { Message, encode } from \"core:message\";\n\
         \n\
         fn stalled(request: Message) -> Message with Process {\n\
         \x20   let _ = cmd`sleep 30`.status();\n\
         \x20   return move request;\n\
         }\n\
         \n\
         #[timeout(seconds = 1)]\n\
         test \"times out\" {\n\
         \x20   let _ = spawn(stalled).unwrap().request(encode(&1).unwrap()).wait();\n\
         }\n",
    )
    .unwrap();

    wado_in(tmp.path())
        .args(["test", "--coverage=lcov"])
        .assert()
        .failure()
        .stdout(predicates::str::contains("test timed out after"));

    let lcov = fs::read_to_string(tmp.path().join("build/coverage/lcov.info")).unwrap();
    assert!(lcov.contains("FNDA:1,stalled\n"), "{lcov}");
}

#[test]
fn coverage_flags_need_coverage() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path());

    wado_in(tmp.path())
        .args(["test", "--coverage-include", "deps"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--coverage-include needs --coverage",
        ));
    wado_in(tmp.path())
        .args(["test", "--coverage-baseline", "b.json"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--coverage-baseline needs --coverage",
        ));
    wado_in(tmp.path())
        .args(["test", "--coverage=html"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--coverage takes lcov, json and baseline, got 'html'",
        ));
    wado_in(tmp.path())
        .args(["test", "--coverage", "--coverage-include", "all"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--coverage-include takes deps and stdlib, got 'all'",
        ));
    wado_in(tmp.path())
        .args(["test", "--coverage", "--no-run"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--coverage has nothing to measure under --no-run",
        ));
}
