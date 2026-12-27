//! `wado test --report-fuel` with `core:fuel`: the regions a test measures,
//! on its result line and in `build/fuel.json`.

use std::fs;
use std::path::Path;

use predicates::prelude::*;

use crate::common::wado_in;

/// A package whose one test measures a short loop, a longer one, and the
/// filling of a `HashMap`.
fn write_package(root: &Path) {
    fs::write(
        root.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"fuel\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        root.join("loops_test.wado"),
        r#"use { measure } from "core:fuel";
use { HashMap } from "core:collections";

fn count(n: i32) -> i32 {
    let mut s = 0;
    for let i of 0..<builtin::black_box(n) {
        s += i;
    }
    return s;
}

fn fill(n: i32) -> i32 {
    let mut map = HashMap::<String, i32>::new();
    for let i of 0..<n {
        map[`key-${i}`] = i;
    }
    return map.len();
}

test "loops" {
    assert measure("short", &mut || count(10)) == 45;
    assert measure("long", &mut || count(1000)) == 499_500;
    assert measure("map", &mut || fill(2000)) == 2000;
}
"#,
    )
    .unwrap();
}

fn report(root: &Path) -> String {
    wado_in(root)
        .args(["test", "--format", "verbose", "--report-fuel"])
        .assert()
        .success()
        .stdout(
            predicate::str::is_match(r"ok   loops \(\S+, fuel \d+; short \d+; long \d+; map \d+\)")
                .unwrap(),
        );
    fs::read_to_string(root.join("build/fuel.json")).unwrap()
}

#[test]
fn regions_are_reported_in_order_and_reproduce() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path());

    let first = report(tmp.path());
    let json: serde_json::Value = serde_json::from_str(&first).unwrap();
    let [entry] = json.as_array().unwrap().as_slice() else {
        panic!("one metered test: {first}");
    };
    assert_eq!(entry["file"], "./loops_test.wado");
    assert_eq!(entry["test"], "loops");
    let regions = entry["regions"].as_array().unwrap();
    let labels: Vec<_> = regions
        .iter()
        .map(|r| r["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["short", "long", "map"]);
    let fuel = |i: usize| regions[i]["fuel"].as_u64().unwrap();
    assert!(fuel(0) < fuel(1), "{first}");
    assert!(
        fuel(0) + fuel(1) + fuel(2) < entry["fuel"].as_u64().unwrap(),
        "{first}"
    );

    // `HashMap::new` hashes under `wasi:random/insecure-seed`, which a metered
    // run fixes.
    assert_eq!(report(tmp.path()), first);
}

/// Inlining `measure` once sank the label's construction between the closure
/// and the closing `spent`, so a longer label cost its region more.
#[test]
fn a_region_does_not_pay_for_its_label() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("label_test.wado"),
        r#"use { measure } from "core:fuel";

fn count() -> i32 {
    let mut s = 0;
    for let i of 0..<builtin::black_box(100) {
        s += i;
    }
    return s;
}

test "labels" {
    measure("a", &mut || count());
    measure("a label long enough that building it costs fuel", &mut || count());
}
"#,
    )
    .unwrap();
    wado_in(tmp.path())
        .args(["test", "--report-fuel", "label_test.wado"])
        .assert()
        .success();
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join("build/fuel.json")).unwrap())
            .unwrap();
    let regions = json[0]["regions"].as_array().unwrap();
    assert_eq!(regions[0]["fuel"], regions[1]["fuel"], "{json}");
}

/// `spent` answers `None` in every unmetered run, so `core:fuel` decides
/// nothing a cache key does not.
#[test]
fn an_unmetered_measure_is_cached() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("count_test.wado"),
        r#"use { measure } from "core:fuel";

test "count" {
    assert measure("count", &mut || builtin::black_box(45)) == 45;
}
"#,
    )
    .unwrap();
    let run = || {
        wado_in(tmp.path())
            .args(["test", "count_test.wado"])
            .assert()
            .success()
    };
    run().stdout(predicate::str::contains("cached:").not());
    run().stdout(predicate::str::contains("cached:  1 files"));
}

#[test]
fn an_unmetered_run_just_runs_the_closure() {
    let tmp = tempfile::tempdir().unwrap();
    write_package(tmp.path());

    wado_in(tmp.path())
        .args(["test", "--format", "verbose"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ok   loops"));
    assert!(!tmp.path().join("build/fuel.json").exists());
}
