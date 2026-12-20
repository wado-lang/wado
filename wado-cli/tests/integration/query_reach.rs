//! `wado query reach`: what each path-scoped declaration and module bound
//! admits, and which of those modules use it. Also how a workspace query,
//! `references` included, treats a module whose analysis errors.

use std::path::Path;

use predicates::prelude::*;
use serde_json::Value;

use crate::common::wado_in;

/// A package whose surface IR `ir.wado` is bounded to lowering and emit, and
/// which only lowering reads.
fn layered_package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    write(
        "wado.toml",
        "[package]\nnamespace = \"acme\"\nname = \"layers\"\nversion = \"0.1.0\"\n",
    );
    write(
        "ir.wado",
        "#![internal(\"./lower.wado\", \"./emit.wado\")]\n\
         internal struct Grammar { internal(\"./lower.wado\") rules: i32 }\n\
         internal(\"./lower.wado\", \"./g4/**\") fn lower_only() -> i32 { return 1; }\n",
    );
    write(
        "lower.wado",
        "use { Grammar, lower_only } from \"./ir.wado\";\n\
         fn lowered(g: Grammar) -> i32 { return g.rules + lower_only(); }\n",
    );
    write("emit.wado", "internal fn emitted() -> i32 { return 0; }\n");
    dir
}

fn reach_json(dir: &Path, extra: &[&str]) -> Vec<Value> {
    let mut args = vec!["query", "reach", "--json"];
    args.extend(extra);
    let out = wado_in(dir).args(&args).assert().success();
    serde_json::from_slice(&out.get_output().stdout).expect("a JSON array")
}

fn entry<'a>(entries: &'a [Value], name: &str) -> &'a Value {
    entries
        .iter()
        .find(|e| e["name"] == name)
        .unwrap_or_else(|| panic!("no entry for {name} in {entries:#?}"))
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect()
}

#[test]
fn a_bound_names_the_modules_it_admits_that_use_nothing() {
    let dir = layered_package();
    let entries = reach_json(dir.path(), &[]);
    let bound = entries
        .iter()
        .find(|e| e["kind"] == "bound")
        .expect("ir.wado's bound");
    assert_eq!(bound["module"], "./ir.wado");
    assert_eq!(strings(&bound["reaches"]), ["./emit.wado", "./lower.wado"]);
    assert_eq!(strings(&bound["used_by"]), ["./lower.wado"]);
    assert_eq!(strings(&bound["unused"]), ["./emit.wado"]);
}

#[test]
fn a_declaration_reaches_what_its_modifier_and_bound_both_admit() {
    let dir = layered_package();
    let entries = reach_json(dir.path(), &[]);
    let lower_only = entry(&entries, "lower_only");
    assert_eq!(strings(&lower_only["reaches"]), ["./lower.wado"]);
    assert_eq!(strings(&lower_only["used_by"]), ["./lower.wado"]);
    assert_eq!(strings(&lower_only["unmatched"]), ["./g4/**"]);
    assert_eq!(lower_only["line"], 3);
    let field = entry(&entries, "Grammar.rules");
    assert_eq!(strings(&field["used_by"]), ["./lower.wado"]);
}

#[test]
fn symbol_narrows_the_report_to_one_declaration() {
    let dir = layered_package();
    let entries = reach_json(dir.path(), &["--symbol", "./ir.wado#lower_only"]);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["name"], "lower_only");
}

#[test]
fn from_lists_what_one_module_is_admitted_to() {
    let dir = layered_package();
    let entries = reach_json(dir.path(), &["--from", "emit.wado"]);
    let kinds: Vec<&Value> = entries.iter().map(|e| &e["kind"]).collect();
    assert_eq!(kinds, ["bound"], "emit.wado reaches the bound alone");
}

#[test]
fn a_path_the_modifier_and_the_bound_both_name_is_reported_once() {
    let dir = layered_package();
    std::fs::remove_file(dir.path().join("lower.wado")).unwrap();
    let entries = reach_json(dir.path(), &[]);
    assert_eq!(
        strings(&entry(&entries, "lower_only")["unmatched"]),
        ["./lower.wado", "./g4/**"]
    );
}

fn with_broken_module(dir: &Path) {
    std::fs::write(
        dir.join("broken.wado"),
        "use { lower_only } from \"./ir.wado\";\n\
         internal fn broken() -> i32 { return \"text\"; }\n",
    )
    .unwrap();
}

const BROKEN_LEFT_OUT: &str = "left out of the result:\n  ./broken.wado\n";

#[test]
fn a_module_whose_analysis_errors_is_left_out_and_named() {
    let dir = layered_package();
    with_broken_module(dir.path());
    let out = wado_in(dir.path())
        .args(["query", "reach", "--json"])
        .assert()
        .success()
        .stderr(predicate::str::contains(BROKEN_LEFT_OUT));
    let entries: Vec<Value> = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(
        strings(&entry(&entries, "lower_only")["used_by"]),
        ["./lower.wado"]
    );
}

#[test]
fn references_names_the_module_it_leaves_out() {
    let dir = layered_package();
    with_broken_module(dir.path());
    wado_in(dir.path())
        .args(["query", "references", "--symbol", "./ir.wado#lower_only"])
        .assert()
        .success()
        .stdout(predicate::str::contains("lower.wado:2:"))
        .stderr(predicate::str::contains(BROKEN_LEFT_OUT));
}

#[test]
fn an_error_in_the_queried_module_warns_rather_than_aborts() {
    let dir = layered_package();
    std::fs::write(
        dir.path().join("emit.wado"),
        "internal fn emitted() -> i32 { return \"text\"; }\n",
    )
    .unwrap();
    wado_in(dir.path())
        .args(["query", "references", "--symbol", "./emit.wado#emitted"])
        .assert()
        .success()
        .stderr(predicate::str::contains("result may be incomplete"));
}

#[test]
fn a_member_reaches_no_further_than_what_encloses_it() {
    let dir = layered_package();
    std::fs::write(
        dir.path().join("narrow.wado"),
        "internal(\"./lower.wado\") struct Narrow {\n\
         internal(\"./lower.wado\", \"./emit.wado\") wide: i32,\n\
         }\n\
         impl Narrow {\n\
         internal(\"./lower.wado\", \"./emit.wado\") fn make() -> i32 { return 0; }\n\
         }\n",
    )
    .unwrap();
    let entries = reach_json(dir.path(), &[]);
    for name in ["Narrow.wide", "Narrow::make"] {
        assert_eq!(strings(&entry(&entries, name)["reaches"]), ["./lower.wado"]);
    }
}

#[test]
fn a_module_left_out_still_matches_the_paths_naming_it() {
    let dir = layered_package();
    std::fs::write(
        dir.path().join("emit.wado"),
        "internal fn emitted() -> i32 { return \"text\"; }\n",
    )
    .unwrap();
    let entries = reach_json(dir.path(), &[]);
    let bound = entries.iter().find(|e| e["kind"] == "bound").unwrap();
    assert_eq!(strings(&bound["unmatched"]), [] as [&str; 0]);
}

#[test]
fn symbol_loads_the_module_it_names_though_discovery_skips_it() {
    let dir = layered_package();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(dir.path().join(".gitignore"), "hidden.wado\n").unwrap();
    std::fs::write(
        dir.path().join("hidden.wado"),
        "internal(\"./lower.wado\") fn hidden_only() -> i32 { return 5; }\n",
    )
    .unwrap();
    let entries = reach_json(dir.path(), &["--symbol", "./hidden.wado#hidden_only"]);
    assert_eq!(entries.len(), 1, "{entries:#?}");
    assert_eq!(entries[0]["name"], "hidden_only");
}

#[test]
fn a_subdirectory_reports_its_own_entries_against_the_whole_package() {
    let dir = layered_package();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(
        dir.path().join("sub/inner.wado"),
        "internal(\"../lower.wado\") fn inner_only() -> i32 { return 2; }\n",
    )
    .unwrap();
    let entries = reach_json(dir.path(), &["sub"]);
    assert_eq!(entries.len(), 1, "{entries:#?}");
    let inner = entry(&entries, "inner_only");
    assert_eq!(strings(&inner["reaches"]), ["./lower.wado"]);
    assert_eq!(strings(&inner["unmatched"]), [] as [&str; 0]);
}

#[test]
fn from_a_path_naming_no_module_is_an_error() {
    let dir = layered_package();
    for path in ["missing.wado", "wado.toml"] {
        wado_in(dir.path())
            .args(["query", "reach", "--from", path])
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!(
                "--from {path}: no such module"
            )));
    }
}

#[test]
fn a_nested_package_is_left_to_its_own_report() {
    let dir = layered_package();
    let child = dir.path().join("child");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(
        child.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"child\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        child.join("lower.wado"),
        "internal fn helper() -> i32 { return 3; }\n",
    )
    .unwrap();
    std::fs::write(
        child.join("ir.wado"),
        "internal(\"./lower.wado\") fn child_only() -> i32 { return 4; }\n",
    )
    .unwrap();
    let entries = reach_json(dir.path(), &[]);
    assert!(
        entries.iter().all(|e| e["name"] != "child_only"),
        "{entries:#?}"
    );
    let from_lower = reach_json(dir.path(), &["--from", "lower.wado"]);
    assert!(
        from_lower.iter().all(|e| e["name"] != "child_only"),
        "{from_lower:#?}"
    );
    wado_in(dir.path())
        .args(["query", "reach", "--from", "child/lower.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no such module in the package"));
    let symbol = reach_json(dir.path(), &["--symbol", "./child/ir.wado#child_only"]);
    assert_eq!(symbol, [] as [Value; 0]);
}

#[test]
fn from_filters_a_directory_without_a_manifest() {
    let dir = layered_package();
    std::fs::remove_file(dir.path().join("wado.toml")).unwrap();
    let entries = reach_json(dir.path(), &["--from", "emit.wado"]);
    let kinds: Vec<&Value> = entries.iter().map(|e| &e["kind"]).collect();
    assert_eq!(kinds, ["bound"]);
}

#[test]
fn from_takes_any_spelling_of_a_module_path() {
    let dir = layered_package();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let entries = reach_json(dir.path(), &["--from", "sub/../emit.wado"]);
    let kinds: Vec<&Value> = entries.iter().map(|e| &e["kind"]).collect();
    assert_eq!(kinds, ["bound"]);
}

#[test]
fn symbol_on_a_declaration_only_its_module_bounds_reports_the_bound() {
    let dir = layered_package();
    let entries = reach_json(dir.path(), &["--symbol", "./ir.wado#Grammar"]);
    assert_eq!(entries.len(), 1, "{entries:#?}");
    assert_eq!(entries[0]["kind"], "bound");
}

#[test]
fn an_associated_constant_is_reported() {
    let dir = layered_package();
    std::fs::write(
        dir.path().join("emit.wado"),
        "internal struct Emitter {}\n\
         impl Emitter { internal(\"./lower.wado\") const LIMIT: i32 = 1; }\n",
    )
    .unwrap();
    let entries = reach_json(dir.path(), &[]);
    assert_eq!(
        strings(&entry(&entries, "Emitter::LIMIT")["reaches"]),
        ["./lower.wado"]
    );
}

#[test]
fn the_text_report_puts_each_entry_under_its_place() {
    let dir = layered_package();
    wado_in(dir.path())
        .args(["query", "reach"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "./ir.wado:3 lower_only internal(\"./lower.wado\", \"./g4/**\")\n",
        ))
        .stdout(predicate::str::contains("  matches nothing: ./g4/**\n"))
        .stdout(predicate::str::contains("  unused: ./emit.wado\n"));
}

#[test]
fn an_entry_named_through_a_directory_finds_its_siblings() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    write(
        "src/lower.wado",
        "internal fn lowered() -> i32 { return 1; }\n",
    );
    write(
        "src/ir.wado",
        "#![internal(\"./lower.wado\", \"./missing.wado\")]\n\
         internal fn ir() -> i32 { return 0; }\n",
    );
    wado_in(dir.path())
        .args(["check", "src/ir.wado"])
        .assert()
        .success()
        .stderr(predicate::str::contains("`./missing.wado` names no file"))
        .stderr(predicate::str::contains("`./lower.wado` names no file").not());
}
