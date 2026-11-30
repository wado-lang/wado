//! `wado query reach`: what each path-scoped declaration and module bound
//! admits, and which of those modules use it.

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
    assert_eq!(bound["module"], "ir.wado");
    assert_eq!(strings(&bound["reaches"]), ["emit.wado", "lower.wado"]);
    assert_eq!(strings(&bound["used_by"]), ["lower.wado"]);
    assert_eq!(strings(&bound["unused"]), ["emit.wado"]);
}

#[test]
fn a_declaration_reaches_what_its_modifier_and_bound_both_admit() {
    let dir = layered_package();
    let entries = reach_json(dir.path(), &[]);
    let lower_only = entry(&entries, "lower_only");
    assert_eq!(strings(&lower_only["reaches"]), ["lower.wado"]);
    assert_eq!(strings(&lower_only["used_by"]), ["lower.wado"]);
    assert_eq!(strings(&lower_only["unmatched"]), ["./g4/**"]);
    assert_eq!(lower_only["line"], 3);
    let field = entry(&entries, "Grammar.rules");
    assert_eq!(strings(&field["used_by"]), ["lower.wado"]);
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

#[test]
fn a_module_whose_analysis_errors_is_left_out_and_named() {
    let dir = layered_package();
    std::fs::write(
        dir.path().join("broken.wado"),
        "use { lower_only } from \"./ir.wado\";\n\
         internal fn broken() -> i32 { return \"text\"; }\n",
    )
    .unwrap();
    let out = wado_in(dir.path())
        .args(["query", "reach", "--json"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "left out of the report:\n  ./broken.wado\n",
        ));
    let entries: Vec<Value> = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(
        strings(&entry(&entries, "lower_only")["used_by"]),
        ["lower.wado"]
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
            "ir.wado:3 lower_only internal(\"./lower.wado\", \"./g4/**\")\n",
        ))
        .stdout(predicate::str::contains("  matches nothing: ./g4/**\n"))
        .stdout(predicate::str::contains("  unused: emit.wado\n"));
}
