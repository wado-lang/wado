//! What a fixture's compile records as read, by which the e2e harness skips one
//! that passed: a read left out keeps a stale pass.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use wado_compiler::CompilerOptions;
use wado_host::HostStubs;
use wado_host::fingerprint::{Input, hex32};
use wado_host::fixture::compile_inputs;
use wado_host::read_log::ReadLog;

use crate::common::{CompiledFixture, compile_fixture_on_worker};

/// Compile `source` as the file at `path`, answering what it read too.
fn compile(path: &Path, source: &str, stubs: HostStubs) -> (CompiledFixture, Option<Vec<Input>>) {
    let reads = Arc::new(ReadLog::default());
    let options = CompilerOptions {
        target_world: Some("test".to_string()),
        ..CompilerOptions::default()
    };
    let compiled = compile_fixture_on_worker(
        path.to_path_buf(),
        source.to_string(),
        options,
        stubs,
        Arc::clone(&reads),
    );
    (compiled, reads.reads())
}

fn unchanged(inputs: &[Input]) -> bool {
    inputs.iter().all(Input::unchanged)
}

#[test]
fn every_file_a_compile_takes_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let files = [
        ("module.wado", "pub fn one() -> i32 { return 1; }"),
        (
            "asset.wat",
            r#"(module (func (export "two") (result i32) (i32.const 2)))"#,
        ),
        ("served.wado", "pub fn three() -> i32 { return 3; }"),
        ("text.txt", "four"),
    ];
    for (name, contents) in files {
        fs::write(dir.path().join(name), contents).unwrap();
    }
    let url = "https://example.com/served.wado";
    let pin = hex32(&Sha256::digest("pub fn three() -> i32 { return 3; }").into());
    let source = format!(
        r#"use {{ one }} from "./module.wado";
use {{ two }} from "./asset.wat" with {{ type: "wat" }};
use {{ three }} from "{url}" with {{ integrity: "sha256:{pin}" }};
use {{ to_string }} from "core:json";
test {{
    assert one() + two() + three() == 6;
    assert to_string(&1).unwrap() == "1";
    assert #include_str("./text.txt") == "four";
}}
"#
    );
    let stubs = HostStubs {
        remote: indexmap::IndexMap::from([(url.to_string(), "served.wado".to_string())]),
        ..HostStubs::default()
    };
    let (compiled, reads) = compile(&dir.path().join("entry.wado"), &source, stubs);
    compiled.wasm.expect("compiles");
    let reads = reads.expect("no read is untracked");
    assert!(unchanged(&reads));
    assert!(reads.iter().any(|input| input.is_file_named("json.wado")));

    for (name, contents) in files {
        let file = dir.path().join(name);
        fs::write(&file, format!("{contents} ")).unwrap();
        assert!(!unchanged(&reads), "{name} is unrecorded");
        fs::write(&file, contents).unwrap();
        assert!(unchanged(&reads));
    }
}

#[test]
fn a_file_a_failed_compile_missed_is_recorded_absent() {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"use { one } from "./later.wado"; test { assert one() == 1; }"#;
    let (compiled, reads) = compile(&dir.path().join("entry.wado"), source, HostStubs::default());
    assert!(compiled.wasm.is_err());
    let reads = reads.expect("no read is untracked");
    assert!(unchanged(&reads));
    fs::write(
        dir.path().join("later.wado"),
        "pub fn one() -> i32 { return 1; }",
    )
    .unwrap();
    assert!(!unchanged(&reads));
}

/// What a generator reads is recorded nowhere, so a compile that ran one
/// vouches for nothing.
#[test]
fn a_compile_that_ran_a_generator_is_untracked() {
    let fixture = Path::new("fixtures/kiln_generated_module_clause_generates.wado");
    let source = fs::read_to_string(fixture).unwrap();
    let stubs = compile_inputs(&source).unwrap().host_stubs();
    let (compiled, reads) = compile(fixture, &source, stubs);
    compiled.wasm.expect("compiles");
    assert_eq!(reads, None);
}
