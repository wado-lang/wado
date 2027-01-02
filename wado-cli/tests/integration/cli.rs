//! End-to-end tests for wado CLI
//!
//! Tests the CLI interface including argument parsing, subcommands,
//! and integration with the compiler.

use std::fs;
use std::path::Path;
use std::time::Duration;

use predicates::prelude::*;
use wado_host::runner::embedded_entry;
#[cfg(unix)]
use wado_host::sandbox;

use crate::common::{custom_sections, wado, wado_in, wado_test, write_kiln_project};

/// A project under a directory whose name contains a space must compile. The
/// entry is passed by ABSOLUTE path so the Kiln harvest uses an absolute
/// resolve base containing the space — the exact input that a space would make
/// a non-URI and panic on (regression for #1417).
#[test]
fn test_compile_project_under_path_with_space() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("My Project");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("eval.wado"),
        "pub fn answer() -> i32 { return 42; }\n",
    )
    .unwrap();
    let main = dir.join("main.wado");
    std::fs::write(
        &main,
        "use { println, Stdout } from \"core:cli\";\n\
         use { answer } from \"./eval.wado\";\n\
         export fn run() with Stdout { println(`answer: ${answer()}`); }\n",
    )
    .unwrap();
    let out = dir.join("out.wasm");

    wado()
        .arg("compile")
        .arg("-o")
        .arg(&out)
        .arg(&main)
        .assert()
        .success();
    assert!(out.exists(), "expected out.wasm to be written");
}

/// `wado build -o -` hands a runner what `wado run` would run, on stdout, and
/// `--embed-entry` names the entry inside it.
#[test]
fn test_build_to_stdout_can_carry_its_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main.wado");
    std::fs::write(
        &main,
        "use { println, Stdout } from \"core:cli\";\n\
         export fn run() with Stdout { println(\"ran\"); }\n",
    )
    .unwrap();
    let build = |extra: &[&str]| {
        wado()
            .arg("build")
            .args(extra)
            .args(["-o", "-"])
            .arg(&main)
            .assert()
            .success()
            .stderr(predicate::str::is_empty())
            .get_output()
            .stdout
            .clone()
    };

    let carrying = build(&["--embed-entry"]);
    assert!(carrying.starts_with(b"\0asm"));
    assert_eq!(
        embedded_entry(&carrying),
        Some(main.display().to_string()),
        "the entry should be in the component"
    );
    assert_eq!(embedded_entry(&build(&[])), None);
}

/// `--max-memory` bounds linear memory and the GC heap alike, under `run` and
/// under `test`, and a guest within it runs although the GC heap would start
/// larger by default.
#[test]
fn test_max_memory_bounds_each_memory() {
    let tmp = tempfile::tempdir().unwrap();
    let write = |name: &str, body: &str| {
        let path = tmp.path().join(name);
        std::fs::write(
            &path,
            format!(
                "use {{ println, Stdout }} from \"core:cli\";\n\
                 use {{ LinearArray }} from \"core:linear\";\n\
                 export fn run() with Stdout {{ {body} println(\"ran\"); }}\n\
                 test {{ {body} }}\n"
            ),
        )
        .unwrap();
        path
    };
    // Each writes an element and reads it back, so no pass drops the
    // allocation as unread.
    let filled = |name: &str, kind: &str, len: &str| {
        format!(
            "let mut {name} = {kind}::<u8>::filled({len}, 1); {name}[12345] = 7; \
             assert {name}[{name}.len() - 1] + {name}[12345] == 8;"
        )
    };
    let within = write(
        "within.wado",
        &(filled("a", "LinearArray", "8 << 20") + &filled("l", "List", "8 << 20")),
    );
    let linear = write("linear.wado", &filled("a", "LinearArray", "64 << 20"));
    let gc = write("gc.wado", &filled("l", "List", "64 << 20"));
    for command in ["run", "test"] {
        let run =
            |file: &std::path::Path, cap: &[&str]| wado().arg(command).args(cap).arg(file).assert();
        run(&within, &["--max-memory", "32m"]).success();
        // A limit off a Wasm page still holds a guest within it.
        run(&within, &["--max-memory", "33554433"]).success();
        for past in [&linear, &gc] {
            run(past, &[]).success();
            run(past, &["--max-memory", "32m"]).failure();
        }
    }
}

/// With no input, the entry comes from the manifest, as under `wado run`.
#[test]
fn test_build_to_stdout_takes_its_entry_from_the_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [world]\n\"wasi:cli/command\" = \"main.wado\"\n",
    )
    .unwrap();
    std::fs::write(tmp.path().join("main.wado"), "export fn run() { }\n").unwrap();

    let built = wado()
        .current_dir(tmp.path())
        .args(["build", "--embed-entry", "-o", "-"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let entry = embedded_entry(&built).expect("the entry should be in the component");
    assert!(entry.ends_with("main.wado"), "entry: {entry}");
}

/// A relative `HOME` names another directory from every working directory, so
/// a checkout could otherwise supply the user's own config.
#[test]
fn test_a_relative_home_reads_no_config_from_the_current_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join(".home/.config/wado");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("config.toml"), "not toml [[[\n").unwrap();
    std::fs::write(tmp.path().join("main.wado"), "export fn run() { }\n").unwrap();

    wado_in(tmp.path())
        .env("HOME", ".home")
        .env_remove("XDG_CONFIG_HOME")
        .args(["run", "main.wado"])
        .assert()
        .success()
        .stderr(predicate::str::contains("config.toml").not());
}

/// `build/<world>.wasm` is the world the manifest declares: a driver given
/// another file runs it without taking that path.
#[test]
fn test_run_of_an_undeclared_file_leaves_the_worlds_artifact_alone() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [world]\n\"wasi:cli/command\" = \"main.wado\"\n",
    )
    .unwrap();
    std::fs::write(tmp.path().join("main.wado"), "export fn run() { }\n").unwrap();
    std::fs::write(tmp.path().join("tool.wado"), "export fn run() { }\n").unwrap();
    let artifact = tmp.path().join("build/wasi-cli-command.wasm");

    wado_in(tmp.path())
        .args(["run", "tool.wado"])
        .assert()
        .success();
    assert!(
        !artifact.exists(),
        "tool.wado took the declared world's path"
    );

    wado_in(tmp.path())
        .args(["run", "main.wado"])
        .assert()
        .success();
    assert!(
        artifact.exists(),
        "the declared entry should build its world"
    );
}

/// A compile that succeeds prints nothing, and says what it wrote only at
/// `--log-level debug`. A runner's build leaves its program's stderr alone
/// because of this.
#[test]
fn test_compile_names_its_output_only_at_debug() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main.wado");
    std::fs::write(
        &main,
        "use { println, Stdout } from \"core:cli\";\n\
         export fn run() with Stdout { println(\"hi\"); }\n",
    )
    .unwrap();
    let out = tmp.path().join("out.wasm");
    let compile = |extra: &[&str]| {
        wado()
            .arg("compile")
            .args(extra)
            .arg("-o")
            .arg(&out)
            .arg(&main)
            .assert()
            .success()
    };
    compile(&[]).stderr(predicate::str::is_empty());
    compile(&["--log-level", "debug"]).stderr(predicate::str::contains(format!(
        "Generated: {}",
        out.display()
    )));
}

/// Constant-argument specialization stops at `--optimize-specializations`
/// clones. That is the compiler's own decision, so a developer trace says so and
/// no remark does.
#[test]
fn test_specialization_cap_is_traced() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main.wado");
    std::fs::write(
        &main,
        "use { println, Stdout } from \"core:cli\";\n\
         export fn run() with Stdout { println(\"hi\"); }\n",
    )
    .unwrap();
    let traced = "main.wado: reached the cap of 0 clones: ";
    let compile = |target: &str, extra: &[&str]| {
        wado()
            .args(["compile", "--compiler-trace", target])
            .args(["--log-level", "info", "-o"])
            .arg(tmp.path().join("out.wasm"))
            .args(extra)
            .arg(&main)
            .assert()
            .success()
    };
    let capped = ["--optimize-specializations", "0"];
    compile("param_specialize", &capped).stderr(predicate::str::contains(traced));
    compile("param_specialize", &[]).stderr(predicate::str::contains("reached the cap").not());
    compile("", &capped).stderr(predicate::str::contains("remark:").not());
}

/// A large function more closures reach than `--optimize-closure-specializations`
/// allows is compiled once, and a developer trace names it.
#[test]
fn test_shared_closure_callee_is_traced() {
    let tmp = tempfile::tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../wado-compiler/tests/fixtures/closure_param_large_callee_shared.wado");
    let compile = |extra: &[&str]| {
        wado()
            .args(["compile", "--compiler-trace", "closure_specialize", "-o"])
            .arg(tmp.path().join("out.wasm"))
            .args(extra)
            .arg(&fixture)
            .assert()
            .success()
    };
    compile(&[]).stderr(predicate::str::contains(
        "mixed is compiled once, not 5 times: the limit is 4",
    ));
    compile(&["--optimize-closure-specializations", "5"])
        .stderr(predicate::str::contains("[closure_specialize]").not());
}

/// A constant computed at run time for no cause in the source is a developer
/// trace. A remark would leave its author nothing to change.
#[test]
fn test_unexplained_constant_is_traced() {
    let tmp = tempfile::tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../wado-compiler/tests/fixtures/const_object_globalization_impure_call.wado");
    let compile = |target: &str| {
        wado()
            .args(["compile", "--compiler-trace", target])
            .args(["--log-level", "info", "-o"])
            .arg(tmp.path().join("out.wasm"))
            .arg(&fixture)
            .assert()
            .success()
    };
    let unexplained = "no call on its path explains it";
    compile("const_region").stderr(
        predicate::str::contains("[const_region] ").and(predicate::str::contains(unexplained)),
    );
    compile("").stderr(predicate::str::contains(unexplained).not());
}

/// A constant written once is traced once, however many callers its body is
/// inlined into.
#[test]
fn test_unexplained_constant_is_traced_once() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main.wado");
    let source = r#"use { println, Stdout } from "core:cli";

global mut BASE: i32 = 0;

#[inline(never)]
fn offset_of(k: i32) -> List<i32> {
    return [BASE + k, 7];
}

#[inline(never)]
fn head(xs: &List<i32>) -> i32 {
    return xs[0];
}

#[inline(always)]
fn spliced() -> i32 {
    let xs = offset_of(5);
    return head(&xs);
}

export fn run() with Stdout {
    BASE = 10;
    println(`${spliced()}`);
    BASE = 20;
    println(`${spliced()}`);
}
"#;
    std::fs::write(&main, source).unwrap();
    wado()
        .args(["compile", "--compiler-trace", "const_region", "-o"])
        .arg(tmp.path().join("out.wasm"))
        .arg(&main)
        .assert()
        .success()
        .stderr(predicate::str::contains("[const_region] ").count(1));
}

/// `wado doc` documents a program without errors. Given one with errors, it
/// reports them and fails, since a page of it would answer wrongly.
#[test]
fn test_doc_reports_an_error_and_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("bad.wado");
    std::fs::write(&file, "pub fn answer() -> i32 { return \"no\"; }\n").unwrap();

    wado()
        .arg("doc")
        .arg(&file)
        .assert()
        .failure()
        .stderr(predicate::str::contains("error"));
}

/// `wado doc` runs the checks over function bodies too: writes, moves, effects
/// and purity.
#[test]
fn test_doc_reports_what_the_body_checks_refuse() {
    let refused = [
        (
            "pub struct P { pub x: i32 }\npub fn set(p: &P) { p.x = 1; }\n",
            "bad.wado:2:",
        ),
        (
            "affine struct Tok { id: i32 }\nfn eat(t: Tok) { let _id = t.id; }\n\
             pub fn twice() { let t = Tok { id: 1 }; eat(t); eat(t); }\n",
            "bad.wado:3:",
        ),
        (
            "use { println } from \"core:cli\";\npub fn greet() { println(\"hi\"); }\n",
            "Stdout",
        ),
        (
            "use { println, Stdout } from \"core:cli\";\n\
             fn loud() -> i32 with Stdout { println(\"hi\"); return 1; }\n\
             pub global N: i32 = loud();\n",
            "bad.wado:3:",
        ),
    ];
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("bad.wado");
    for (source, reported) in refused {
        std::fs::write(&file, source).unwrap();
        wado()
            .arg("doc")
            .arg(&file)
            .assert()
            .failure()
            .stdout("")
            .stderr(predicate::str::contains(reported));
    }
}

/// A page needs no handler for the effect an import's `provider` supplies.
#[test]
fn test_doc_discharges_a_provided_effect() {
    let fixtures = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../wado-compiler/tests/fixtures/sub"
    );
    let tmp = tempfile::tempdir().unwrap();
    for name in ["hlc.wasm", "hl_ext.wado"] {
        std::fs::copy(format!("{fixtures}/{name}"), tmp.path().join(name)).unwrap();
    }
    let file = tmp.path().join("lib.wado");
    std::fs::write(
        &file,
        "use { Hlc } from \"./hlc.wasm\" with { type: \"wasm\", provider: \"./hl_ext.wado\" };\n\
         pub fn wrap(s: String) -> String { return Hlc::wrap(s, \"wado\").text; }\n",
    )
    .unwrap();
    wado()
        .arg("doc")
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains("pub fn wrap"));
}

/// `wado spec` prints a bundled section by its anchor, and a hit of its search
/// is that same argument.
#[test]
fn test_spec_prints_and_searches_the_bundled_specification() {
    wado()
        .args(["spec", "control-flow#let-else"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("### Let Else\n"));
    wado()
        .args(["spec", "--search", "let else"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("control-flow#let-else  "));
    wado()
        .args(["spec", "no-such-document"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("`wado spec` lists them"));
}

/// `wado doc --search` searches the files it is given, as it documents them.
#[test]
fn test_doc_search_searches_its_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("lib.wado");
    std::fs::write(
        &file,
        "/// Doubles a number.\npub fn twice(n: i32) -> i32 { return n * 2; }\n",
    )
    .unwrap();

    wado()
        .args(["doc", "--search", "doubles"])
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "  twice\n    pub fn twice(n: i32) -> i32\n",
        ));
    wado()
        .args(["doc", "--search", "x", "--format", "json"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("takes no --format"));
}

/// Write a minimal manifest-driven CLI package under `dir` and return the
/// output path to compile to.
fn write_metadata_project(dir: &std::path::Path) {
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\n\
         namespace = \"acme\"\n\
         name = \"app\"\n\
         version = \"0.3.0\"\n\
         description = \"A demo\"\n\
         repository = \"https://github.com/acme/app\"\n\
         license = \"MIT\"\n\
         authors = [\"Alice\"]\n\
         repository-directory = \"sub/app\"\n\n\
         [world]\n\
         \"wasi:cli/command\" = \"src/main.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src").join("main.wado"), "export fn run() {}\n").unwrap();
}

#[test]
fn test_build_embeds_package_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_metadata_project(dir);
    let out = dir.join("out.wasm");

    wado_in(dir)
        .arg("build")
        .arg("-o")
        .arg(&out)
        .assert()
        .success();

    let sections = custom_sections(&out);
    let value = |name: &str| {
        sections
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, d)| String::from_utf8_lossy(d).into_owned())
    };
    assert_eq!(value("description").as_deref(), Some("A demo"));
    assert_eq!(value("version").as_deref(), Some("0.3.0"));
    assert_eq!(
        value("source").as_deref(),
        Some("https://github.com/acme/app")
    );
    assert_eq!(value("licenses").as_deref(), Some("MIT"));
    assert_eq!(value("authors").as_deref(), Some("Alice"));
    assert_eq!(
        value("org.wado-lang.package.repository-directory").as_deref(),
        Some("sub/app")
    );
}

#[test]
fn test_build_default_output_to_build_dir() {
    // Without -o, `wado build` writes build/<world>.wasm at the manifest root,
    // not into the source tree.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_metadata_project(dir);

    wado_in(dir).arg("build").assert().success();

    assert!(
        dir.join("build").join("wasi-cli-command.wasm").exists(),
        "expected build/wasi-cli-command.wasm"
    );
    assert!(
        !dir.join("src").join("main.wasm").exists(),
        "must not write into the source tree"
    );
}

#[test]
fn test_build_all_declared_worlds() {
    // A package with a library world and a hosted world: `wado build` (no
    // selector) builds both into build/, one artifact per world.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\n\
         namespace = \"acme\"\n\
         name = \"app\"\n\
         version = \"0.1.0\"\n\
         lib = \"src/lib.wado\"\n\n\
         [world]\n\
         \"wasi:cli/command\" = \"src/main.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "export fn add(a: i32, b: i32) -> i32 { return a + b; }\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("main.wado"), "export fn run() {}\n").unwrap();

    wado_in(dir).arg("build").assert().success();

    assert!(
        dir.join("build").join("lib.wasm").exists(),
        "expected build/lib.wasm for the library world"
    );
    assert!(
        dir.join("build").join("wasi-cli-command.wasm").exists(),
        "expected build/wasi-cli-command.wasm for the hosted world"
    );
}

#[test]
fn test_build_world_selector_builds_one() {
    // `--world <fq>` restricts the build to a single declared world.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_metadata_project(dir);

    wado_in(dir)
        .args(["build", "--world", "wasi:cli/command"])
        .assert()
        .success();

    assert!(dir.join("build").join("wasi-cli-command.wasm").exists());
}

#[test]
fn test_compile_file_arg_does_not_embed_metadata() {
    // The same project, but the entry passed as an explicit file: a standalone
    // target, so no package metadata is embedded.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_metadata_project(dir);
    let out = dir.join("out.wasm");

    wado_in(dir)
        .arg("compile")
        .arg("-o")
        .arg(&out)
        .arg("src/main.wado")
        .assert()
        .success();

    let sections = custom_sections(&out);
    assert!(
        !sections.iter().any(|(n, _)| n == "description"),
        "file-arg compile must not embed metadata, got {sections:?}"
    );
}

#[test]
fn test_build_lib_embeds_component_type_without_interface_collision() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"shapes\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "export struct Point { pub x: f64, pub y: f64 }\nexport fn identity(p: Point) -> Point { return p; }\n",
    )
    .unwrap();
    let out = dir.join("out.wasm");

    wado_in(dir)
        .arg("build")
        .arg("--lib")
        .arg("-o")
        .arg(&out)
        .assert()
        .success();

    let sections = custom_sections(&out);
    assert!(
        sections.iter().any(|(n, _)| n == "component-type"),
        "library build must embed the component-type section, got {sections:?}"
    );
}

#[test]
fn test_wit_lib_emits_root_world() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"shapes\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "export struct Point { pub x: f64, pub y: f64 }\nexport fn identity(p: Point) -> Point { return p; }\n",
    )
    .unwrap();

    wado_in(dir)
        .arg("wit")
        .arg("--lib")
        .assert()
        .success()
        .stdout(predicate::str::contains("world root {"))
        .stdout(predicate::str::contains("interface shapes {"))
        .stdout(predicate::str::contains("world shapes").not());
}

/// A function `export(…)` maps onto a world export appears in the WIT as that
/// export, not under its own name.
#[test]
fn test_wit_names_mapped_export_by_world() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("app.wado");
    std::fs::write(
        &file,
        "use { Command } from \"wasi:cli\";\nexport(Command::run) fn main() {\n}\n",
    )
    .unwrap();

    wado()
        .arg("wit")
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains("export wasi:cli/run@"))
        .stdout(predicate::str::contains("export main").not());
}

/// A program that starts a worker exports its interface beside the world's
/// own, whatever its entry is named.
#[test]
fn test_wit_exports_the_worker_interface_beside_the_world() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("app.wado");
    std::fs::write(
        &file,
        "use { spawn, Worker } from \"core:worker\";\n\
         use { Message } from \"core:message\";\n\
         fn respond(request: Message) -> Message { return move request; }\n\
         export fn run() with Worker { let _ = spawn(respond); }\n",
    )
    .unwrap();

    wado()
        .arg("wit")
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains("export wasi:cli/run@"))
        .stdout(predicate::str::contains("export core:worker/respond@0.1.0"))
        .stdout(predicate::str::contains("export respond").not());
}

/// `wado run` starts workers, each answering with the entry it was given.
#[test]
fn test_run_answers_requests_on_workers() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("app.wado");
    std::fs::write(
        &file,
        "use { println, Stdout } from \"core:cli\";\n\
         use { spawn, Worker } from \"core:worker\";\n\
         use { Message, RequestError, Responder, decode, encode } from \"core:message\";\n\
         fn squared(request: Message) -> Message {\n\
             let n = decode::<i32>(&request).unwrap();\n\
             return encode(&(n * n)).unwrap();\n\
         }\n\
         export fn run() with (Stdout, Worker, Responder) {\n\
             let mut workers: List<Responder> = [];\n\
             for let _i of 0..<4 { workers.push(spawn(squared).unwrap()); }\n\
             let mut pending: List<AsyncCall<Result<Message, RequestError>>> = [];\n\
             for let i of 0..<4 { pending.push(workers[i].request(encode(&(i + 1)).unwrap())); }\n\
             let mut sum = 0;\n\
             for let call of move pending { sum += decode::<i32>(&(move call).wait().unwrap()).unwrap(); }\n\
             println(`${sum}`);\n\
         }\n",
    )
    .unwrap();

    wado()
        .arg("run")
        .arg(&file)
        .assert()
        .success()
        .stdout("30\n");
}

/// `spawn` refuses a closure with its reason, in a program that names no
/// entry as well as in one that does.
#[test]
fn test_run_spawn_refuses_a_closure() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("app.wado");
    std::fs::write(
        &file,
        "use { spawn, Worker } from \"core:worker\";\n\
         use { Message } from \"core:message\";\n\
         export fn run() with Worker {\n\
             let tag = 1;\n\
             let _ = spawn(|request: Message| { let _ = tag; return move request; });\n\
         }\n",
    )
    .unwrap();

    wado()
        .arg("run")
        .arg(&file)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "a worker's entry is a function the program declares",
        ));
}

/// A worker reaches what its program does under `wado run`, `core:eval`
/// included, which only `wado` serves.
#[test]
fn test_run_worker_reaches_what_its_program_does() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("app.wado");
    std::fs::write(
        &file,
        "use { print, Stdout } from \"core:cli\";\n\
         use { eval, EvalHost } from \"core:eval\";\n\
         use { spawn, Worker } from \"core:worker\";\n\
         use { Message, Responder, decode, encode } from \"core:message\";\n\
         fn evaluated(request: Message) -> Message with EvalHost {\n\
             let source = decode::<String>(&request).unwrap();\n\
             return encode(&eval(source).unwrap().stdout).unwrap();\n\
         }\n\
         export fn run() with (Stdout, Worker, Responder) {\n\
             let program = `use { println, Stdout } from \"core:cli\";\n\
         export fn run() with Stdout { println(\"from a worker\"); }`;\n\
             let answer = spawn(evaluated).unwrap().request(encode(&program).unwrap()).wait().unwrap();\n\
             print(decode::<String>(&answer).unwrap());\n\
         }\n",
    )
    .unwrap();

    wado()
        .arg("run")
        .arg(&file)
        .assert()
        .success()
        .stdout("from a worker\n");
}

/// A worker's `eval` runs while the test that started it waits, even where
/// that test holds the runner's only CPU.
#[test]
fn test_worker_evaluates_while_its_test_waits() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"evals\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("evals_test.wado"),
        "use { eval, EvalHost } from \"core:eval\";\n\
         use { spawn } from \"core:worker\";\n\
         use { Message, decode, encode } from \"core:message\";\n\
         fn evaluated(request: Message) -> Message with EvalHost {\n\
             let source = decode::<String>(&request).unwrap();\n\
             return encode(&eval(source).unwrap().stdout).unwrap();\n\
         }\n\
         test \"a worker evaluates\" {\n\
             let program = `use { println, Stdout } from \"core:cli\";\n\
         export fn run() with Stdout { println(\"evaluated\"); }`;\n\
             let answer = spawn(evaluated).unwrap().request(encode(&program).unwrap()).wait().unwrap();\n\
             assert decode::<String>(&answer).unwrap() == \"evaluated\\n\";\n\
         }\n",
    )
    .unwrap();

    wado_in(tmp.path())
        .args(["test", "--parallel", "1"])
        .assert()
        .success();
}

#[test]
fn test_wit_lib_conflicts_with_world() {
    wado()
        .arg("wit")
        .arg("--lib")
        .arg("--world")
        .arg("wasi:cli/command")
        .assert()
        .failure()
        .stderr(predicate::str::contains("mutually exclusive"));
}

#[test]
fn test_build_os_skips_metadata() {
    // -Os strips symbols for minimal frontend delivery; package metadata is
    // dropped too, matching the WIT section.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_metadata_project(dir);
    let out = dir.join("out.wasm");

    wado_in(dir)
        .arg("build")
        .arg("-Os")
        .arg("-o")
        .arg(&out)
        .assert()
        .success();

    let sections = custom_sections(&out);
    assert!(
        !sections.iter().any(|(n, _)| n == "description"),
        "-Os must not embed metadata, got {sections:?}"
    );
}

#[test]
fn test_build_os_embed_metadata_forces_on() {
    // --embed-metadata overrides the -Os default-off, mirroring --embed-wit.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_metadata_project(dir);
    let out = dir.join("out.wasm");

    wado_in(dir)
        .arg("build")
        .arg("-Os")
        .arg("--embed-metadata")
        .arg("-o")
        .arg(&out)
        .assert()
        .success();

    let sections = custom_sections(&out);
    assert!(
        sections.iter().any(|(n, _)| n == "description"),
        "--embed-metadata must force metadata on under -Os, got {sections:?}"
    );
}

#[test]
fn test_build_no_embed_metadata_opts_out() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    write_metadata_project(dir);
    let out = dir.join("out.wasm");

    wado_in(dir)
        .arg("build")
        .arg("--no-embed-metadata")
        .arg("-o")
        .arg(&out)
        .assert()
        .success();

    let sections = custom_sections(&out);
    assert!(
        !sections.iter().any(|(n, _)| n == "description"),
        "--no-embed-metadata must opt out, got {sections:?}"
    );
}

#[test]
fn test_help() {
    wado()
        .arg("--help")
        .assert()
        .success()
        .stderr(predicate::str::contains("Usage: wado <command>"))
        .stderr(predicate::str::contains("compile"))
        .stderr(predicate::str::contains("run"));
}

/// The one-line summary in the command list must describe the whole
/// subcommand, matching `wado check --help`.
#[test]
fn test_help_summarizes_check_as_verifying_a_source_file() {
    wado()
        .arg("--help")
        .assert()
        .success()
        .stderr(predicate::str::is_match(
            r"check \[options\] \[file\.wado \| dir\] +Verify a source file and its Kiln generators",
        )
        .unwrap());
}

/// `--help` must print usage rather than start the language server on stdio.
#[test]
fn test_lsp_help_does_not_start_the_server() {
    wado()
        .args(["lsp", "--help"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Usage: wado lsp"));
}

#[test]
fn test_run_propagates_a_guest_exit_code() {
    // `wasi:cli/exit` reaches wasmtime as `Err(I32Exit)`, indistinguishable
    // from a trap unless it is classified.
    wado()
        .args(["run", "wado-cli/tests/fixtures/run_exit_code.wado"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("run_exit_code: bad input"))
        .stderr(predicate::str::contains("Runtime error").not())
        .stderr(predicate::str::contains("wasm backtrace").not());
}

/// A profiled run refuses what it cannot honour before the guest runs, so
/// neither stands in for what the run itself would report.
#[test]
fn test_run_profile_refuses_a_bad_budget_or_path_before_running() {
    wado()
        .env("WADO_PROFILE_MAX_SECS", "30s")
        .args([
            "run",
            "--profile",
            "guest,scratchpad/profile.json",
            "wado-cli/tests/fixtures/run_exit_code.wado",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not '30s'"))
        .stderr(predicate::str::contains("run_exit_code: bad input").not());
    wado()
        .args([
            "run",
            "--profile",
            "guest,no-such-directory/profile.json",
            "wado-cli/tests/fixtures/run_exit_code.wado",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot write the profile to"))
        .stderr(predicate::str::contains("run_exit_code: bad input").not());
}

/// A profile that fails to write as the run ends does not replace what the run
/// reported: `/dev/full` opens, and every write to it fails.
#[cfg(target_os = "linux")]
#[test]
fn test_run_reports_its_own_outcome_over_a_profile_it_could_not_write() {
    wado()
        .args([
            "run",
            "--profile",
            "guest,/dev/full",
            "wado-cli/tests/fixtures/run_exit_code.wado",
        ])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("run_exit_code: bad input"))
        .stderr(predicate::str::contains("No space left on device"));
}

#[test]
fn test_version() {
    wado()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::starts_with("wado "))
        .stdout(predicate::str::contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn test_no_args_shows_usage() {
    wado()
        .assert()
        .failure()
        .stderr(predicate::str::contains("Usage: wado"));
}

#[test]
fn test_unknown_command() {
    wado()
        .arg("unknown")
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown command"));
}

#[test]
fn test_compile_wat_to_stdout() {
    // Subprocess-only because `--wat-to-stdout` writes to actual stdout;
    // capturing it in-process would require redirecting std file
    // descriptors, which we have not done yet. The file-output and
    // opt-level variants moved to `tests/run_inprocess.rs`.
    wado()
        .args(["compile", "--wat-to-stdout", "example/hello.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("(component"));
}

#[test]
fn test_compile_world_test_exports_tests() {
    // `--world test` targets the synthetic test world: the entry module's
    // `test` blocks become component exports (kebab-cased, plus a
    // `org.wado-lang.test-names` custom section), and no `run` entry point is required.
    wado()
        .args([
            "compile",
            "--world",
            "test",
            "--wat-to-stdout",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("test-0-simple"))
        .stdout(predicate::str::contains("org.wado-lang.test-names"));
}

#[test]
fn test_compile_world_default_requires_run() {
    // Without `--world test` the same file targets `wasi:cli/command`, which
    // requires a `run` entry point the fixture does not define — proof the
    // world selection actually changes compilation.
    wado()
        .args([
            "compile",
            "--wat-to-stdout",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("run"));
}

#[test]
fn test_check_world_test_accepts_test_only_module() {
    // `wado check --world test` type-checks against the test world, so a
    // module with only `test` blocks (no `run`) passes.
    wado()
        .args([
            "check",
            "--world",
            "test",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .success();
}

#[test]
fn test_check_world_default_checks_a_non_entry_module_as_a_library() {
    // A module no `[world]` entry names is a library, so `check` requires no
    // world entry point of it (issue #2059).
    wado()
        .args(["check", "wado-compiler/tests/fixtures/test_decl.wado"])
        .assert()
        .success();
}

#[test]
fn test_check_named_world_requires_its_entry_point() {
    // Naming the world opts into its entry-point contract, which this fixture
    // does not satisfy.
    wado()
        .args([
            "check",
            "--world",
            "wasi:cli/command",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("run"));
}

#[test]
fn test_check_with_no_file_checks_every_declared_world() {
    // `check` takes `build`'s targets: the library world and each `[world]`
    // entry, each against its own contract. The CLI world's entry is missing
    // its `run`, which is what the check has to catch.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\n\
         name = \"checkall\"\n\
         namespace = \"wado\"\n\
         version = \"0.1.0\"\n\
         lib = \"lib.wado\"\n\n\
         [world.\"wasi:cli/command\"]\n\
         entry = \"main.wado\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("lib.wado"),
        "export fn answer() -> i32 { return 42; }\n",
    )
    .unwrap();
    std::fs::write(dir.join("main.wado"), "fn helper() -> i32 { return 1; }\n").unwrap();

    wado()
        .current_dir(dir)
        .arg("check")
        .assert()
        .failure()
        .stderr(predicate::str::contains("run"));

    // The library world alone is satisfied, so selecting it passes.
    std::fs::write(dir.join("main.wado"), "export fn run() { let _ = 1; }\n").unwrap();
    wado().current_dir(dir).arg("check").assert().success();
}

/// Past the manifest's entries, a member is given a world by a generator
/// clause naming it, or names its own; one that exports with neither fails.
#[test]
fn test_check_gives_each_member_a_world() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_kiln_project(
        root,
        "worlds",
        r#"use { Request, Response, OutputFile, Error } from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> {
    return Result::Ok(Response {
        files: [OutputFile {
            path: "hello.wado",
            content: `${req.origin().header()}pub fn hello() -> i32 { return 1; }\n`,
            is_entry: true,
        }],
    });
}
"#,
        b"schema\n",
    );
    std::fs::write(
        root.join("tool.wado"),
        "use { Command } from \"wasi:cli\";\n\
         export(Command::run) fn main() {}\n",
    )
    .unwrap();
    wado_in(root).arg("check").assert().success();

    std::fs::write(root.join("stray.wado"), "export fn run() {}\n").unwrap();
    wado_in(root)
        .arg("check")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "`run` is exported, but nothing gives this module a world",
        ));
}

/// A generator clause gives its generator a world from a file the package's
/// tests leave out, as from any other.
#[test]
fn test_check_gives_a_generator_its_world_from_an_excluded_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write_kiln_project(
        root,
        "excluded",
        r#"use { Request, Response, OutputFile, Error } from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> {
    return Result::Ok(Response {
        files: [OutputFile {
            path: "hello.wado",
            content: `${req.origin().header()}pub fn hello() -> i32 { return 1; }\n`,
            is_entry: true,
        }],
    });
}
"#,
        b"schema\n",
    );
    std::fs::write(root.join("src/main.wado"), "export fn run() {}\n").unwrap();
    std::fs::write(
        root.join("src/uses_gen.wado"),
        "use { hello } from \"./schema.bin\" with { generator: { module: \"./gen.wado\" } };\n\
         pub fn greet() -> i32 { return hello(); }\n",
    )
    .unwrap();
    let manifest = std::fs::read_to_string(root.join("wado.toml")).unwrap();
    std::fs::write(
        root.join("wado.toml"),
        format!("{manifest}\n[test]\nexclude = [\"src/uses_gen.wado\"]\n"),
    )
    .unwrap();
    wado_in(root).arg("check").assert().success();
}

/// Checking a package decides unused items over all its files: a test file's
/// helper is test code, and an `internal` item another file calls is used.
#[test]
fn test_check_decides_unused_items_over_the_package() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\n\
         name = \"unused\"\n\
         namespace = \"wado\"\n\
         version = \"0.1.0\"\n\
         lib = \"lib.wado\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("lib.wado"),
        "use { helper } from \"./impl.wado\";\n\
         pub fn api() -> i32 { return helper(); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("impl.wado"),
        "internal fn helper() -> i32 { return 1; }\n\
         internal fn tested_only() -> i32 { return 2; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("impl_test.wado"),
        "use { tested_only } from \"./impl.wado\";\n\
         fn check(n: i32) -> bool { return n > 0; }\n\
         test { assert check(tested_only()); }\n",
    )
    .unwrap();

    wado()
        .current_dir(dir)
        .arg("check")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "function `tested_only` is only used by tests",
        ))
        .stderr(predicate::str::contains("`helper`").not())
        .stderr(predicate::str::contains("`check`").not());
}

/// A package's entries offer its API however the manifest spells their path
/// and whether or not its tests cover them.
#[test]
fn test_check_offers_the_api_of_every_declared_entry() {
    let cases = [
        ("lib = \"src/../lib.wado\"\n", ""),
        ("lib = \"lib.wado\"\n", "[test]\nexclude = [\"lib.wado\"]\n"),
    ];
    for (lib, test) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("wado.toml"),
            format!(
                "[package]\nname = \"api\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\n{lib}\n{test}"
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("lib.wado"),
            "use { helper } from \"./impl.wado\";\n\
             pub fn api() -> i32 { return helper(); }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("impl.wado"),
            "internal fn helper() -> i32 { return 1; }\n",
        )
        .unwrap();

        wado()
            .current_dir(dir)
            .arg("check")
            .assert()
            .success()
            .stderr(predicate::str::contains("never used").not());
    }
}

/// A lint reports in the package's own modules alone, checked as a package or
/// as one file: a dependency is not the consumer's to fix.
#[test]
fn test_check_reports_no_lint_in_a_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    let greet = tmp.path().join("greet");
    std::fs::create_dir_all(&greet).unwrap();
    std::fs::write(
        greet.join("wado.toml"),
        "[package]\nname = \"greet\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\nlib = \"a.wado\"\n",
    )
    .unwrap();
    std::fs::write(
        greet.join("a.wado"),
        "use { Doubled } from \"./t.wado\";\n\
         use { TreeSet } from \"core:collections\";\n\
         pub fn n() -> i32 { let n = 21; return n.doubled(); }\n\
         fn dead() {}\n",
    )
    .unwrap();
    std::fs::write(
        greet.join("t.wado"),
        "pub trait Doubled with () { fn doubled(&self) -> i32; }\n\
         impl Doubled for i32 { fn doubled(&self) -> i32 { return self * 2; } }\n",
    )
    .unwrap();
    let app = tmp.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(
        app.join("wado.toml"),
        "[package]\nname = \"app\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\nlib = \"lib.wado\"\n\n\
         [dependencies]\n\"wado:greet\" = { path = \"../greet\" }\n",
    )
    .unwrap();
    std::fs::write(
        app.join("lib.wado"),
        "use { n } from \"wado:greet\";\npub fn api() -> i32 { return n(); }\n",
    )
    .unwrap();

    for args in [&["check"][..], &["check", "lib.wado"]] {
        wado()
            .current_dir(&app)
            .args(args)
            .assert()
            .success()
            .stderr(predicate::str::contains("greet").not());
    }
}

/// A file outside the package's directory belongs to the package whose
/// manifest encloses it, or is a package of its own where none does. Its items
/// are not the consumer's to lint, and its `internal` items stay in its package.
#[test]
fn test_a_file_outside_the_package_is_another_package() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join("wado.toml"),
        "[package]\nname = \"other\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\nlib = \"o.wado\"\n",
    )
    .unwrap();
    std::fs::write(
        other.join("o.wado"),
        "use { base } from \"./p.wado\";\n\
         pub fn o() -> i32 { return base(); }\n\
         internal fn o_internal() -> i32 { return 2; }\n\
         pub fn o_unused() {}\n\
         fn o_dead() {}\n",
    )
    .unwrap();
    std::fs::write(
        other.join("p.wado"),
        "internal fn base() -> i32 { return 1; }\n",
    )
    .unwrap();
    let loose = tmp.path().join("loose");
    std::fs::create_dir_all(&loose).unwrap();
    std::fs::write(
        loose.join("s.wado"),
        "pub fn s() -> i32 { return 3; }\nfn s_dead() {}\n",
    )
    .unwrap();
    let app = tmp.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(
        app.join("wado.toml"),
        "[package]\nname = \"app\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\nlib = \"lib.wado\"\n\n\
         [dependencies]\n\"wado:other\" = { path = \"../other\" }\n\
         \"lib:loose\" = { path = \"../loose/s.wado\" }\n",
    )
    .unwrap();
    std::fs::write(
        app.join("lib.wado"),
        "use { o } from \"wado:other\";\n\
         use { s } from \"lib:loose\";\n\
         pub fn api() -> i32 { return o() + s(); }\n",
    )
    .unwrap();

    for args in [&["check"][..], &["check", "lib.wado"]] {
        wado()
            .current_dir(&app)
            .args(args)
            .assert()
            .success()
            .stderr(predicate::str::contains("never used").not())
            .stderr(predicate::str::contains("unused").not());
    }

    std::fs::write(
        app.join("lib.wado"),
        "use { o_internal } from \"wado:other\";\n\
         pub fn api() -> i32 { return o_internal(); }\n",
    )
    .unwrap();
    wado()
        .current_dir(&app)
        .args(["check", "lib.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "symbol 'o_internal' is `internal` to 'wado:other@0.1.0/o.wado' and cannot be imported from another package",
        ));
}

/// A relative import of a path dependency's file reaches the module the
/// dependency names, so a type it declares is one type either way.
#[test]
fn test_a_relative_import_into_a_path_dependency_is_the_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"other\"\nversion = \"0.1.0\"\nlib = \"o.wado\"\n",
    )
    .unwrap();
    std::fs::write(
        other.join("o.wado"),
        "pub struct P { pub x: i32 }\npub fn make() -> P { return P { x: 1 }; }\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("main.wado"),
        "use { P } from \"lib:other\" with { path: \"./other\" };\n\
         use { make } from \"./other/o.wado\";\n\
         export fn run() { let p: P = make(); assert p.x == 1; }\n",
    )
    .unwrap();

    wado()
        .current_dir(tmp.path())
        .args(["check", "main.wado"])
        .assert()
        .success();
}

/// An entry under no manifest declares no package boundary, so every file it
/// reaches is in its package.
#[test]
fn test_modules_in_no_package_share_one_scope() {
    let tmp = tempfile::tempdir().unwrap();
    // Above the workspace, so a file under it that no package holds is in none.
    std::fs::write(
        tmp.path().join("wado.toml"),
        "[package]\nname = \"outer\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let ws = tmp.path().join("ws");
    for dir in ["script", "lib", "pkg"] {
        std::fs::create_dir_all(ws.join(dir)).unwrap();
    }
    std::fs::write(
        ws.join("wado-workspace.toml"),
        "[workspace]\nmembers = []\n",
    )
    .unwrap();
    std::fs::write(
        ws.join("lib/x.wado"),
        "internal fn x() -> i32 { return 1; }\n",
    )
    .unwrap();
    std::fs::write(
        ws.join("script/s.wado"),
        "use { x } from \"../lib/x.wado\";\npub fn s() -> i32 { return x(); }\n",
    )
    .unwrap();
    std::fs::write(
        ws.join("pkg/wado.toml"),
        "[package]\nname = \"pkg\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        ws.join("pkg/p.wado"),
        "internal fn p() -> i32 { return 2; }\n",
    )
    .unwrap();

    wado()
        .current_dir(ws.join("script"))
        .args(["check", "s.wado"])
        .assert()
        .success();

    std::fs::write(
        ws.join("script/s.wado"),
        "use { p } from \"../pkg/p.wado\";\npub fn s() -> i32 { return p(); }\n",
    )
    .unwrap();
    wado()
        .current_dir(ws.join("script"))
        .args(["check", "s.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "symbol 'p' is `internal` to 'wado:pkg@0.1.0/p.wado' and cannot be imported from another package",
        ));
}

/// A module the package's code reaches is the package's own, whether or not
/// `wado test` runs it.
#[test]
fn test_check_reports_a_test_excluded_module_the_package_reaches() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::create_dir_all(dir.join("src/gen")).unwrap();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nname = \"pkg\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n\n\
         [test]\nexclude = [\"src/gen\"]\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/lib.wado"),
        "use { helper } from \"./gen/x.wado\";\npub fn api() -> i32 { return helper(); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/gen/x.wado"),
        "pub fn helper() -> i32 { return 1; }\nfn dead_one() {}\n",
    )
    .unwrap();

    wado()
        .current_dir(dir)
        .arg("check")
        .assert()
        .success()
        .stderr(predicate::str::contains("`dead_one` is never used"));
}

/// A `pub` trait the entry re-exports offers its default bodies beyond the
/// package, so a helper only one of them calls is used, though the trait is
/// declared in a module the manifest does not name.
#[test]
fn test_check_counts_a_re_exported_trait_default_body_as_used() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nname = \"pkg\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\nlib = \"lib.wado\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("lib.wado"),
        "pub use { Shape } from \"./shape.wado\";\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("shape.wado"),
        "pub trait Shape with () {\n    fn area(&self) -> i32;\n    fn doubled(&self) -> i32 {\n        return twice(self.area());\n    }\n}\n\n\
         fn twice(n: i32) -> i32 {\n    return n * 2;\n}\n",
    )
    .unwrap();

    wado()
        .current_dir(dir)
        .arg("check")
        .assert()
        .success()
        .stderr(predicate::str::contains("never used").not());
}

/// `--no-lint`, `--lint` and `--lint-generated` set one value, so the last one
/// given decides where the lints report.
#[test]
fn test_lint_flags_choose_where_lints_report() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("main.wado"),
        "use { g } from \"./g.wado\";\nfn dead_own() {}\nexport fn run() { g(); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("g.wado"),
        "#![generated(by = \"test\")]\npub fn g() {}\nfn dead_generated() {}\n",
    )
    .unwrap();

    let cases: [(&[&str], bool, bool); 5] = [
        (&[], true, false),
        (&["--lint-generated"], true, true),
        (&["--no-lint"], false, false),
        (&["--no-lint", "--lint"], true, false),
        (&["--lint-generated", "--no-lint"], false, false),
    ];
    for (flags, own, generated) in cases {
        let report = |name: &str, expected: bool| {
            let found = predicate::str::contains(format!("`{name}` is never used"));
            if expected {
                found.boxed()
            } else {
                found.not().boxed()
            }
        };
        wado()
            .current_dir(dir)
            .args(["compile", "--wat-to-stdout"])
            .args(flags)
            .arg("main.wado")
            .assert()
            .success()
            .stderr(report("dead_own", own))
            .stderr(report("dead_generated", generated));
    }
}

/// `wado check --no-lint` skips the package's unused pass, which only lints
/// need.
#[test]
fn test_check_no_lint_reports_no_unused_item() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nname = \"pkg\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\nlib = \"lib.wado\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("lib.wado"),
        "pub fn api() -> i32 { return 1; }\nfn dead_one() {}\n",
    )
    .unwrap();

    wado()
        .current_dir(dir)
        .arg("check")
        .assert()
        .success()
        .stderr(predicate::str::contains("`dead_one` is never used"));
    wado()
        .current_dir(dir)
        .args(["check", "--no-lint"])
        .assert()
        .success()
        .stderr(predicate::str::contains("never used").not());
}

/// A member's file name reaches the package's load as written, whatever
/// characters a string literal escapes.
#[test]
fn test_check_loads_a_member_whose_name_a_string_literal_escapes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nname = \"pkg\"\nnamespace = \"wado\"\nversion = \"0.1.0\"\nlib = \"lib.wado\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("lib.wado"), "pub fn api() -> i32 { return 1; }\n").unwrap();
    std::fs::write(
        dir.join("a\"b_test.wado"),
        "use { api } from \"./lib.wado\";\nfn dead_one() {}\ntest { assert api() == 1; }\n",
    )
    .unwrap();

    wado()
        .current_dir(dir)
        .arg("check")
        .assert()
        .success()
        .stderr(predicate::str::contains("`dead_one` is never used"));
}

/// A directory names the project to check, so a workspace member is reachable
/// without changing directory first.
#[test]
fn test_check_takes_a_directory_as_the_project_to_check() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let pkg = dir.join("member");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("wado.toml"),
        "[package]\n\
         name = \"member\"\n\
         namespace = \"wado\"\n\
         version = \"0.1.0\"\n\
         lib = \"lib.wado\"\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("lib.wado"),
        "export fn answer() -> i32 { return 42; }\n",
    )
    .unwrap();

    wado()
        .current_dir(dir)
        .args(["check", "member"])
        .assert()
        .success();

    std::fs::write(
        pkg.join("lib.wado"),
        "export fn answer() -> i32 { return; }\n",
    )
    .unwrap();
    wado()
        .current_dir(dir)
        .args(["check", "member"])
        .assert()
        .failure();
}

#[test]
fn test_library_export_reaching_a_resource_is_refused() {
    // A handle from another interface has no export index in the library's own
    // instance type, and the CM emitter used to panic on the missing entry. A
    // declaration the signature names carries one just as the signature does,
    // so the guard follows fields, payloads and a newtype base.
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        "export fn take(d: Descriptor) -> i32 { return 1; }",
        "export affine struct Holder { pub d: Descriptor }\n\
         export fn take(h: Holder) -> i32 { return 1; }",
        "export affine variant Payload { Open(Descriptor), Closed }\n\
         export fn take(p: Payload) -> i32 { return 1; }",
        "export type Handle = Descriptor;\n\
         export fn take(h: Handle) -> i32 { return 1; }",
    ];
    for (i, case) in cases.iter().enumerate() {
        let src = dir.path().join(format!("lib{i}.wado"));
        std::fs::write(
            &src,
            format!("use {{ Descriptor }} from \"wasi:filesystem\";\n{case}\n"),
        )
        .unwrap();
        wado()
            .args(["check", src.to_str().unwrap()])
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot carry a resource handle"));
    }
}

#[test]
fn test_library_export_reaching_a_resource_through_an_alias_is_refused() {
    // The signature spells the alias, and only the reference site says which
    // declaration that is. Matching the spelling against declared names finds
    // nothing, and the emitter reaches the missing entry and panics.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("other.wado"),
        "use { Descriptor } from \"wasi:filesystem\";\n\
         export affine struct Holder { pub d: Descriptor }\n",
    )
    .unwrap();
    let src = dir.path().join("lib.wado");
    std::fs::write(
        &src,
        "use { Holder as Held } from \"./other.wado\";\n\
         export fn take(h: Held) -> i32 { let _ = move h; return 1; }\n",
    )
    .unwrap();

    wado()
        .args(["check", src.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot carry a resource handle"));
}

#[test]
fn test_run_hello() {
    wado()
        .args(["run", "example/hello.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Hello, world!"));
}

/// The fuel `wado run --report-fuel` reports on stderr.
fn reported_fuel(args: &[&str]) -> u64 {
    let out = wado().args(args).output().unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    stderr
        .lines()
        .find_map(|l| l.strip_prefix("fuel "))
        .unwrap_or_else(|| panic!("no fuel line on stderr:\n{stderr}"))
        .parse()
        .unwrap()
}

/// Fuel counts Wasm operators, so pure computation spends the same fuel on
/// every run, whatever the machine and its load.
#[test]
fn test_run_report_fuel_is_deterministic() {
    let args = [
        "run",
        "--report-fuel",
        "wado-cli/tests/fixtures/run_pure.wado",
    ];
    let first = reported_fuel(&args);
    assert!(first > 0);
    assert_eq!(first, reported_fuel(&args));
}

/// A guest that exits on purpose still spent fuel getting there.
#[test]
fn test_run_reports_fuel_on_guest_exit() {
    let args = [
        "run",
        "--report-fuel",
        "wado-cli/tests/fixtures/run_exit_code.wado",
    ];
    assert!(reported_fuel(&args) > 0);
}

#[test]
fn test_run_reports_no_fuel_unasked() {
    wado()
        .args(["run", "example/hello.wado"])
        .assert()
        .success()
        .stderr(predicate::str::contains("fuel").not());
}

/// A heap this small fills many times over, so every line a collection writes
/// shows up, and the total counts them.
#[test]
fn test_run_gc_log_reports_each_collection() {
    let out = wado()
        .args([
            "run",
            "--gc-log",
            "--gc-heap-initial",
            "1m",
            "wado-cli/tests/fixtures/run_allocates.wado",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    let collections = stderr
        .lines()
        .filter(|l| l.starts_with("gc ") && l.contains(": paused "))
        .count();
    assert!(collections > 1, "no collection on stderr:\n{stderr}");
    let total = format!("gc total: {collections} collections, paused ");
    assert!(stderr.contains(&total), "no `{total}` on stderr:\n{stderr}");
}

#[test]
fn test_run_reports_no_gc_unasked() {
    wado()
        .args([
            "run",
            "--gc-heap-initial",
            "1m",
            "wado-cli/tests/fixtures/run_allocates.wado",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("gc ").not());
}

/// The program name is what `wado run` was given, never `wado` itself, and
/// `args()` holds what follows it.
#[test]
fn test_run_program_name_and_args() {
    wado()
        .args([
            "run",
            "wado-cli/tests/fixtures/run_args.wado",
            "--",
            "-x",
            "y",
        ])
        .assert()
        .success()
        .stdout(
            r#"Option::Some("wado-cli/tests/fixtures/run_args.wado") ["-x", "y"]"#.to_owned()
                + "\n",
        );
}

/// `example/cat.wado` prints every file it is given, in order, and not itself.
#[test]
fn test_run_cat_prints_each_file() {
    let hello = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../example/hello.wado"
    ))
    .unwrap();
    wado()
        .args([
            "run",
            "example/cat.wado",
            "example/hello.wado",
            "example/hello.wado",
        ])
        .assert()
        .success()
        .stdout(hello.repeat(2));
}

/// Like cat(1), `example/cat.wado` reports a file it cannot open, prints the
/// rest, and exits with a failure.
#[test]
fn test_run_cat_fails_on_a_missing_file() {
    let hello = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../example/hello.wado"
    ))
    .unwrap();
    wado()
        .args([
            "run",
            "example/cat.wado",
            "example/no-such-file",
            "example/hello.wado",
        ])
        .assert()
        .failure()
        .stdout(hello)
        .stderr(predicates::str::contains(
            "cat: example/no-such-file: cannot open: ErrorCode::NoEntry",
        ));
}

/// `core:args::from_env` parses what follows the program name.
#[test]
fn test_run_args_reach_from_env() {
    wado()
        .args([
            "run",
            "wado-cli/tests/fixtures/run_args_from_env.wado",
            "--jobs",
            "4",
            "in.txt",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("input=in.txt jobs=4"));
}

/// A run writes the program's output and nothing else.
#[test]
fn test_run_announces_nothing() {
    wado()
        .args(["run", "example/hello.wado"])
        .assert()
        .success()
        .stderr(predicate::str::is_empty());
}

/// Every subcommand that compiles takes the `--compiler-*` options, and lists
/// them apart from the options for whoever writes a program.
#[test]
fn test_every_compiling_subcommand_takes_the_compiler_options() {
    for command in [
        "build", "check", "compile", "dump", "exe", "lean", "run", "serve", "test",
    ] {
        let help = wado()
            .args([command, "--compiler-trace", "inline"])
            .args(["--compiler-list-optimizer-passes", "--help"])
            .assert()
            .success();
        let help = String::from_utf8(help.get_output().stderr.clone()).unwrap();
        let (_, developer) = help
            .split_once("\nFor developing the compiler itself")
            .unwrap_or_else(|| panic!("`wado {command} --help` has no such heading:\n{help}"));
        assert_eq!(developer.matches("  --compiler-").count(), 5, "{help}");
    }
}

/// What a `--compiler-*` option prints reaches stderr, which every
/// `optimizer-debug` recipe depends on.
#[test]
fn test_compiler_options_print_to_stderr() {
    let run = |options: &[&str]| {
        wado()
            .arg("run")
            .args(options)
            .arg("example/hello.wado")
            .assert()
            .success()
    };
    let listed = "[pass] nir/inline\n";
    run(&["--compiler-list-optimizer-passes"]).stderr(predicate::str::contains(listed));
    run(&[
        "--compiler-dump-before-optimizer-pass",
        "nir/inline",
        "--compiler-dump-after-optimizer-pass",
        "wir/peephole, nir/inline",
    ])
    .stderr(
        predicate::str::contains("=== NIR before nir/inline ===")
            .and(predicate::str::contains("=== NIR after nir/inline ==="))
            .and(predicate::str::contains(listed).not()),
    );
    run(&[
        "--compiler-skip-optimizer-pass",
        "nir/inline",
        "--compiler-dump-after-optimizer-pass",
        "nir/inline",
    ])
    .stderr(predicate::str::is_empty());
}

#[test]
fn test_test_passing() {
    wado_test()
        .args(["wado-compiler/tests/fixtures/test_decl.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("2 passed, 0 failed"));
}

#[test]
fn test_test_installs_the_stdlib_before_anything_reaches_it() {
    // A dev build takes the stdlib from its host, and the prewarm workers
    // reached it first: one swallowed panic per worker (issue #2102).
    wado_test()
        .args(["wado-compiler/tests/fixtures/test_decl.wado"])
        .assert()
        .success()
        .stderr(predicate::str::contains("panicked").not());
}

#[test]
fn test_test_evaluates_on_a_single_cpu_permit() {
    // An `eval` compile takes its test's only permit, so the test must be able
    // to take it back once the compile ends.
    wado_test()
        .args(["--parallel", "1", "wado-compiler/lib/core/eval_test.wado"])
        .timeout(Duration::from_secs(300))
        .assert()
        .success()
        .stdout(predicate::str::contains(" 0 failed"));
}

#[test]
fn test_test_failing() {
    wado_test()
        .args(["wado-cli/tests/fixtures/test_fail.wado"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("1 passed, 1 failed"));
}

#[test]
fn test_test_skips_a_passed_file_until_something_it_read_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let dep = tmp.path().join("dep.wado");
    let body = |n: i32| format!("pub fn two() -> i32 {{\n    return {n};\n}}\n");
    std::fs::write(&dep, body(2)).unwrap();
    let main = tmp.path().join("main_test.wado");
    std::fs::write(
        &main,
        "use { two } from \"./dep.wado\";\n\ntest \"adds\" {\n    assert two() + 1 == 3;\n}\n",
    )
    .unwrap();
    let run = || wado().arg("test").arg(&main).assert();

    run()
        .success()
        .stdout(predicate::str::contains("cached:").not());
    run()
        .success()
        .stdout(predicate::str::contains("cached:  1 files"))
        .stdout(predicate::str::contains("1 passed, 0 failed"));
    wado_test()
        .arg(&main)
        .assert()
        .success()
        .stdout(predicate::str::contains("cached:").not());

    std::fs::write(&dep, body(3)).unwrap();
    run()
        .failure()
        .stdout(predicate::str::contains("0 passed, 1 failed"));
    // A failure is never cached.
    run()
        .failure()
        .stdout(predicate::str::contains("cached:").not());
    // A file in no package caches in the user cache, never beside itself.
    assert!(!tmp.path().join("build").exists());
}

/// `wasi:random/insecure` and `insecure-seed` answer the same on every run of
/// `wado test`, so a test that hashes, or draws them, depends on nothing its
/// compile did not read.
#[test]
fn test_test_caches_a_pass_that_drew_insecure_randomness() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("random_test.wado");
    std::fs::write(
        &main,
        r#"use { Insecure } from "wasi:random";
use { HashMap } from "core:collections";

test "draws" {
    let mut m = HashMap::<String, u64>::new();
    m["k"] = Insecure::get_insecure_random_u64();
    assert m.len() == 1;
}
"#,
    )
    .unwrap();
    let run = || wado().arg("test").arg(&main).assert().success();

    run().stdout(predicate::str::contains("cached:").not());
    run().stdout(predicate::str::contains("cached:  1 files"));
}

/// The compile looked for a `wado-workspace.toml` above the package and found
/// none, so one appearing there is a changed input.
#[test]
fn test_test_compiles_again_once_a_workspace_governs_the_package() {
    let tmp = tempfile::tempdir().unwrap();
    let pkg = tmp.path().join("pkg");
    std::fs::create_dir(&pkg).unwrap();
    std::fs::write(
        pkg.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"p\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let main = pkg.join("main_test.wado");
    std::fs::write(&main, "test \"t\" {\n    assert 1 + 1 == 2;\n}\n").unwrap();
    let run = || wado().arg("test").arg(&main).assert().success();

    run();
    run().stdout(predicate::str::contains("cached:  1 files"));
    std::fs::write(
        tmp.path().join("wado-workspace.toml"),
        "[workspace]\nmembers = [\"pkg\"]\n",
    )
    .unwrap();
    run().stdout(predicate::str::contains("cached:").not());
}

/// The workspace names its members, so a directory beside them is no input: a
/// fresh checkout holds no `build/` at the root, and a run creates one there.
#[test]
fn test_test_caches_whatever_directories_sit_beside_the_members() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("wado-workspace.toml"),
        "[workspace]\nmembers = [\"pkg\"]\n",
    )
    .unwrap();
    let pkg = tmp.path().join("pkg");
    std::fs::create_dir(&pkg).unwrap();
    std::fs::write(
        pkg.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"p\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let main = pkg.join("main_test.wado");
    std::fs::write(&main, "test \"t\" {\n    assert 1 + 1 == 2;\n}\n").unwrap();
    let run = || wado().arg("test").arg(&main).assert().success();

    run();
    run().stdout(predicate::str::contains("cached:  1 files"));
    std::fs::remove_dir_all(tmp.path().join("build")).unwrap();
    std::fs::create_dir(tmp.path().join("scratch")).unwrap();
    run().stdout(predicate::str::contains("cached:  1 files"));
}

/// An environment variable the compile read is an input like a file: a run
/// that sees another value compiles again.
#[test]
fn test_test_caches_a_file_whose_compile_read_the_environment() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("param_test.wado");
    std::fs::write(
        &main,
        "#[param(from_env = \"PARAM_TEST_N\")]\nglobal N: i32 = 1;\n\ntest \"t\" {\n    assert N == 1;\n}\n",
    )
    .unwrap();
    let run = || wado().arg("test").arg(&main).assert();

    run().success();
    run()
        .success()
        .stdout(predicate::str::contains("cached:  1 files"));
    wado()
        .env("PARAM_TEST_N", "2")
        .arg("test")
        .arg(&main)
        .assert()
        .failure()
        .stdout(predicate::str::contains("0 passed, 1 failed"));
}

/// `wado run` takes the component it built from the cache while nothing the
/// compile read has changed, and a file in no package keeps that cache in the
/// user cache rather than beside itself.
#[cfg(unix)]
#[test]
fn test_run_reuses_its_component_until_something_it_read_changes() {
    use std::os::unix::fs::MetadataExt;

    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let scripts = tmp.path().join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let dep = scripts.join("dep.wado");
    let body = |n: i32| format!("pub fn n() -> i32 {{\n    return {n};\n}}\n");
    std::fs::write(&dep, body(1)).unwrap();
    let main = scripts.join("main.wado");
    std::fs::write(
        &main,
        "use { println, Stdout } from \"core:cli\";\nuse { n } from \"./dep.wado\";\n\nexport fn run() with Stdout {\n    println(`${n()}`);\n}\n",
    )
    .unwrap();
    let run = |expected: &str| {
        wado_in(&scripts)
            .env("XDG_CACHE_HOME", cache.path())
            .args(["run", "main.wado"])
            .assert()
            .success()
            .stdout(format!("{expected}\n"));
    };
    let entry = || {
        let dir = cache.path().join("wado/run");
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        assert_eq!(entries.len(), 1, "one entry per entry file and options");
        std::fs::metadata(&entries[0]).unwrap().ino()
    };

    run("1");
    let first = entry();
    run("1");
    assert_eq!(entry(), first, "an unchanged run writes no entry");
    std::fs::write(&dep, body(2)).unwrap();
    run("2");
    assert_ne!(entry(), first, "an edited import compiles again");
    assert_eq!(
        std::fs::read_dir(&scripts).unwrap().count(),
        2,
        "nothing is written beside the script"
    );
}

/// A cache entry names every file the compile read, and a path that is not
/// UTF-8 cannot be written into one: the run goes ahead uncached. APFS refuses
/// such a name (`EILSEQ`), so on macOS the case never arises.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn test_run_compiles_a_file_under_a_directory_whose_name_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp
        .path()
        .join(std::ffi::OsStr::from_bytes(b"not-utf8-\xff"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\nexport fn run() with Stdout {\n    println(\"hi\");\n}\n",
    )
    .unwrap();
    wado_in(&dir)
        .args(["run", "main.wado"])
        .assert()
        .success()
        .stdout("hi\n");
}

/// The package metadata a project's component embeds is read outside the
/// compile, so the cached component is checked against it too.
#[test]
fn test_run_rebuilds_a_cached_component_once_its_license_file_changes() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"lic\"\nversion = \"0.1.0\"\nlicense-file = \"LICENSE\"\n\n[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    std::fs::write(
        tmp.path().join("src/main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\nexport fn run() with Stdout {\n    println(\"hi\");\n}\n",
    )
    .unwrap();
    let embedded_license = |text: &str| {
        std::fs::write(tmp.path().join("LICENSE"), text).unwrap();
        wado_in(tmp.path())
            .args(["run", "src/main.wado"])
            .assert()
            .success();
        let cached: Vec<_> = std::fs::read_dir(tmp.path().join("build/run"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "wasm"))
            .collect();
        assert_eq!(cached.len(), 1);
        custom_sections(&cached[0])
            .into_iter()
            .find(|(name, _)| name == "org.wado-lang.license")
            .map(|(_, payload)| String::from_utf8(payload).unwrap())
    };
    assert_eq!(embedded_license("one").as_deref(), Some("one"));
    assert_eq!(embedded_license("two").as_deref(), Some("two"));
}

#[test]
fn test_clean_global_removes_the_user_cache() {
    let cache = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(cache.path().join("wado/run")).unwrap();
    std::fs::write(cache.path().join("wado/run/x.json"), "{}").unwrap();
    wado()
        .env("XDG_CACHE_HOME", cache.path())
        .args(["clean", "--global"])
        .assert()
        .success();
    assert!(!cache.path().join("wado").exists());
    assert!(cache.path().exists(), "only wado's own directory goes");
    wado()
        .args(["clean", "--global", "--all"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("pass one"));
}

#[test]
fn test_clean_global_ignores_a_relative_xdg_cache_home() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".cache/wado")).unwrap();
    std::fs::create_dir_all(cwd.path().join("rel/wado")).unwrap();
    wado_in(cwd.path())
        .env("HOME", home.path())
        .env("XDG_CACHE_HOME", "rel")
        .args(["clean", "--global"])
        .assert()
        .success();
    assert!(cwd.path().join("rel/wado").exists());
    assert!(!home.path().join(".cache/wado").exists());
}

#[test]
fn test_test_reruns_a_passed_file_once_a_transitive_path_dependency_names_another_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let greet = tmp.path().join("greet");
    std::fs::create_dir_all(&greet).unwrap();
    let manifest = |lib: &str| {
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"greet\"\nversion = \"0.1.0\"\nlib = \"{lib}\"\n"
        )
    };
    std::fs::write(greet.join("wado.toml"), manifest("a.wado")).unwrap();
    std::fs::write(greet.join("a.wado"), "pub fn n() -> i32 { return 1; }\n").unwrap();
    std::fs::write(greet.join("b.wado"), "pub fn n() -> i32 { return 2; }\n").unwrap();
    let mid = tmp.path().join("mid");
    std::fs::create_dir_all(&mid).unwrap();
    std::fs::write(
        mid.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"mid\"\nversion = \"0.1.0\"\nlib = \"mid.wado\"\n\n[dependencies]\n\"lib:greet\" = { path = \"../greet\" }\n",
    )
    .unwrap();
    std::fs::write(mid.join("mid.wado"), "pub use { n } from \"lib:greet\";\n").unwrap();
    let app = tmp.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\n\"lib:mid\" = { path = \"../mid\" }\n",
    )
    .unwrap();
    std::fs::write(
        app.join("app_test.wado"),
        "use { n } from \"lib:mid\";\n\ntest \"one\" {\n    assert n() == 1;\n}\n",
    )
    .unwrap();
    let run = || wado().arg("test").arg(app.join("app_test.wado")).assert();

    run().success();
    run()
        .success()
        .stdout(predicate::str::contains("cached:  1 files"));
    std::fs::write(greet.join("wado.toml"), manifest("b.wado")).unwrap();
    run()
        .failure()
        .stdout(predicate::str::contains("0 passed, 1 failed"));
}

/// A file's package is decided by the manifests above it, so adding one reruns
/// a passed file that a relative import reaches across it.
#[test]
fn test_test_reruns_a_passed_file_once_a_package_boundary_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"other\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        other.join("o.wado"),
        "use { base } from \"./inner/p.wado\";\npub fn o() -> i32 { return base(); }\n",
    )
    .unwrap();
    std::fs::create_dir_all(other.join("inner")).unwrap();
    std::fs::write(
        other.join("inner/p.wado"),
        "internal fn base() -> i32 { return 1; }\n",
    )
    .unwrap();
    let app = tmp.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(
        app.join("a_test.wado"),
        "use { o } from \"../other/o.wado\";\n\ntest \"one\" {\n    assert o() == 1;\n}\n",
    )
    .unwrap();
    let run = || wado().arg("test").arg(app.join("a_test.wado")).assert();

    run().success();
    run()
        .success()
        .stdout(predicate::str::contains("cached:  1 files"));
    std::fs::write(
        other.join("inner/wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"inner\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    run()
        .failure()
        .stdout(predicate::str::contains("cached:").not());
}

/// The package a module is in is the one its path names, `..` after a
/// symlinked directory folded by text.
#[cfg(unix)]
#[test]
fn test_a_package_root_is_found_where_the_module_path_names() {
    let tmp = tempfile::tempdir().unwrap();
    let pkgs = tmp.path().join("real/pkgs");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(pkgs.join("app")).unwrap();
    std::fs::create_dir_all(work.join("other")).unwrap();
    std::fs::write(
        work.join("other/wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"other\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        work.join("other/o.wado"),
        "use { base } from \"./p.wado\";\npub fn o() -> i32 { return base(); }\n",
    )
    .unwrap();
    std::fs::write(
        work.join("other/p.wado"),
        "internal fn base() -> i32 { return 1; }\n",
    )
    .unwrap();
    std::fs::write(
        pkgs.join("app/main.wado"),
        "use { o } from \"../other/o.wado\";\nexport fn run() { assert o() == 1; }\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(pkgs.join("app"), work.join("app")).unwrap();

    wado()
        .current_dir(&work)
        .args(["check", "app/main.wado"])
        .assert()
        .success();
}

#[test]
fn test_test_reruns_a_passed_file_under_a_compiler_option() {
    // A pass from the cache compiles nothing, so it would print nothing.
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("env_test.wado");
    std::fs::write(&main, "test \"t\" {\n    assert 1 + 1 == 2;\n}\n").unwrap();
    let run = |options: &[&str]| {
        wado()
            .arg("test")
            .args(options)
            .arg(&main)
            .assert()
            .success()
    };
    run(&[]);
    for _ in 0..2 {
        run(&["--compiler-skip-optimizer-pass", "nir/inline"])
            .stdout(predicate::str::contains("cached:").not());
    }
    run(&[]).stdout(predicate::str::contains("cached:"));
}

/// A file without tests compiles to the same outcome while nothing it read
/// changed, whatever it imports, so its compile is cached like a pass.
#[test]
fn test_test_caches_the_compile_of_a_file_without_tests() {
    let tmp = tempfile::tempdir().unwrap();
    let empty = tmp.path().join("empty_test.wado");
    let helper = tmp.path().join("helper.wado");
    std::fs::write(&helper, "pub fn g() -> i32 {\n    return 1;\n}\n").unwrap();
    std::fs::write(
        &empty,
        "use { println, Stdout } from \"core:cli\";\nuse { MonotonicClock } from \"wasi:clocks\";\nuse { g } from \"./helper.wado\";\n\npub fn f() with (Stdout, MonotonicClock) {\n    println(`${MonotonicClock::now()} ${g()}`);\n}\n",
    )
    .unwrap();
    let run = || wado().arg("test").arg(&empty).assert();

    run()
        .success()
        .stdout(predicate::str::contains("skip:"))
        .stdout(predicate::str::contains("cached:").not());
    run()
        .success()
        .stdout(predicate::str::contains("cached:  1 files"))
        .stdout(predicate::str::contains("skip:").not());
    std::fs::write(&helper, "pub fn g() -> i32 {\n    return \"one\";\n}\n").unwrap();
    run()
        .failure()
        .stdout(predicate::str::contains("compile: 0 ok, 1 failed"));
}

#[test]
fn test_test_reports_on_every_run_what_a_cache_cannot_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let fuel = tmp.path().join("fuel_test.wado");
    std::fs::write(&fuel, "test \"t\" {\n    assert 1 + 1 == 2;\n}\n").unwrap();
    for _ in 0..2 {
        wado()
            .args(["test", "--report-fuel"])
            .arg(&fuel)
            .assert()
            .success()
            .stdout(predicate::str::is_match(r"fuel \d+").unwrap());
    }
}

/// A test blocked on a host future runs no wasm, so no epoch interrupts it; the
/// timeout still ends it.
#[cfg(unix)]
#[test]
fn test_test_times_out_a_guest_blocked_on_the_host() {
    if sandbox::availability() != sandbox::Availability::Available {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("blocked_test.wado");
    std::fs::write(
        &file,
        "use { cmd } from \"core:process\";\n\n#[timeout(seconds = 1)]\ntest \"blocked\" {\n    let _ = cmd`sleep 30`.status();\n}\n",
    )
    .unwrap();
    wado_test()
        .arg(&file)
        .timeout(Duration::from_secs(60))
        .assert()
        .failure()
        .stdout(predicate::str::contains("test timed out after 1s"));
}

/// A worker blocked on a host future runs no wasm either, so no epoch ends it:
/// its test's timeout does, and the port it listens on is free before the next
/// test starts. The first test waits up to 4 s for the worker to listen.
#[cfg(unix)]
#[test]
fn test_test_timeout_ends_a_worker_blocked_on_the_host() {
    if sandbox::availability() != sandbox::Availability::Available {
        return;
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("held_test.wado");
    std::fs::write(
        &file,
        format!(
            "use {{ println, Stdout }} from \"core:cli\";\n\
             use {{ cmd, Process }} from \"core:process\";\n\
             use {{ spawn }} from \"core:worker\";\n\
             use {{ Message, encode }} from \"core:message\";\n\
             use {{ TcpSocket, IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, ErrorCode }} from \"wasi:sockets\";\n\n\
             fn address() -> IpSocketAddress {{\n\
                 return IpSocketAddress::Ipv4(Ipv4SocketAddress {{ port: {port}, address: [127, 0, 0, 1] }});\n\
             }}\n\n\
             fn listening() -> Result<TcpSocket, ErrorCode> with TcpSocket {{\n\
                 let socket = TcpSocket::create(IpAddressFamily::Ipv4)?;\n\
                 socket.bind(address())?;\n\
                 let _ = socket.listen()?;\n\
                 return Ok(move socket);\n\
             }}\n\n\
             fn held(request: Message) -> Message with (Process, TcpSocket) {{\n\
                 let _socket = listening().unwrap();\n\
                 let _ = cmd`sleep 30`.status();\n\
                 return move request;\n\
             }}\n\n\
             #[timeout(seconds = 5)]\n\
             test \"a worker holds the port\" {{\n\
                 let worker = spawn(held).unwrap();\n\
                 let call = worker.request(encode(&0).unwrap());\n\
                 let mut holding = false;\n\
                 for let _i of 0..<40 {{\n\
                     let probe = TcpSocket::create(IpAddressFamily::Ipv4).unwrap();\n\
                     holding = probe.connect(address()).wait() matches {{ Ok(_) }};\n\
                     if holding {{ break; }}\n\
                     let _ = cmd`sleep 0.1`.status();\n\
                 }}\n\
                 assert holding;\n\
                 println(\"the worker holds the port\");\n\
                 let _ = (move call).wait();\n\
             }}\n\n\
             test \"the port is free once that test times out\" {{\n\
                 assert listening() matches {{ Ok(_) }};\n\
             }}\n"
        ),
    )
    .unwrap();
    wado_test()
        .args(["--parallel", "1", "--net", "127.0.0.1"])
        .arg(&file)
        .timeout(Duration::from_secs(60))
        .assert()
        .failure()
        .stdout(predicate::str::contains("the worker holds the port"))
        .stdout(predicate::str::contains("test timed out after 5s"))
        .stdout(predicate::str::contains("1 passed, 1 failed"));
}

/// `--process-read` lets a child read a path outside the guest's grants, and
/// that path alone.
#[cfg(unix)]
#[test]
fn test_run_process_read_opens_a_path_to_the_child() {
    use std::os::unix::fs::PermissionsExt;

    if sandbox::availability() != sandbox::Availability::Available {
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let tool = tempfile::tempdir().unwrap();
    std::fs::write(tool.path().join("data.txt"), "from the tool").unwrap();
    std::fs::write(
        work.path().join("main.wado"),
        "use { args, print, Stdout, Environment } from \"core:cli\";\nuse { cmd, Process } from \"core:process\";\n\nexport fn run() with (Stdout, Environment, Process) {\n    let path = args()[0];\n    print(String::from_utf8_lossy(cmd`cat ${path}`.read().unwrap()));\n}\n",
    )
    .unwrap();
    let data = tool.path().join("data.txt");
    let run = |extra: &[&std::ffi::OsStr]| {
        wado_in(work.path())
            .arg("run")
            .args(extra)
            .arg("main.wado")
            .arg(&data)
            .assert()
    };

    run(&[]).failure();
    run(&["--process-read".as_ref(), tool.path().as_os_str()])
        .success()
        .stdout("from the tool");

    // `[process] read` in the user config opens it the same way, unless
    // another user can write the file.
    let config_home = tempfile::tempdir().unwrap();
    let config = config_home.path().join("wado").join("config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!(
            "[process]\nread = [{:?}]\n",
            tool.path().display().to_string()
        ),
    )
    .unwrap();
    let run_configured = || {
        wado_in(work.path())
            .env("XDG_CONFIG_HOME", config_home.path())
            .args(["run", "main.wado"])
            .arg(&data)
            .assert()
    };
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();
    run_configured().success().stdout("from the tool");
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o666)).unwrap();
    run_configured()
        .failure()
        .stderr(predicate::str::contains(format!(
            "warning: ignoring {}: other users can write it",
            config.display()
        )));
}

/// A program the sandbox would refuse to execute is named, with the grant
/// that lets it run, once however often the guest tries it. Run through a
/// link, it is judged where the link leads.
#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "the sandbox judges a path where its links lead"
)]
fn test_run_names_a_program_the_sandbox_refuses_and_its_grant() {
    use std::os::unix::fs::PermissionsExt;

    if sandbox::availability() != sandbox::Availability::Available {
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let tool = tempfile::tempdir().unwrap();
    let tool_dir = tool.path().canonicalize().unwrap().join("real");
    let real = tool_dir.join("tool.sh");
    std::fs::create_dir(&tool_dir).unwrap();
    std::fs::write(&real, "#!/bin/sh\necho tool\n").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
    let program = tool.path().canonicalize().unwrap().join("tool");
    std::os::unix::fs::symlink(&real, &program).unwrap();
    std::fs::write(
        work.path().join("main.wado"),
        "use { args, Environment } from \"core:cli\";\nuse { Command, Process } from \"core:process\";\n\nexport fn run() with (Environment, Process) {\n    for let _ of 0..<2 {\n        let _ = Command::new(args()[0]).status();\n    }\n}\n",
    )
    .unwrap();
    let warning = format!(
        "warning: core:process: `{}` is {}, a link to {}, outside the guest's grants and the system baseline\nhelp: let a child run it with `--process-read {}`",
        program.display(),
        program.display(),
        real.display(),
        real.display()
    );
    let refused = wado_in(work.path())
        .args(["run", "main.wado"])
        .arg(&program)
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let refused = String::from_utf8(refused).unwrap();
    assert_eq!(refused.matches(&warning).count(), 1, "{refused}");
    wado_in(work.path())
        .args(["run", "--process-read"])
        .arg(&real)
        .arg("main.wado")
        .arg(&program)
        .assert()
        .success()
        .stderr(predicate::str::contains("core:process").not());
}

/// A child that fails after the filter refused it a call is reported with the
/// call, once however often the guest runs it. `setsid --wait` from util-linux
/// exits 1 when its `setsid` is refused.
#[cfg(target_os = "linux")]
#[test]
fn test_run_names_what_the_sandbox_refused_a_failing_child() {
    if sandbox::availability() != sandbox::Availability::Available {
        return;
    }
    let work = tempfile::tempdir().unwrap();
    std::fs::write(
        work.path().join("main.wado"),
        "use { Command, Process } from \"core:process\";\n\nexport fn run() with Process {\n    for let _ of 0..<2 {\n        let _ = Command::new(\"setsid\").arg(\"--wait\").arg(\"true\").status();\n    }\n}\n",
    )
    .unwrap();
    let stderr = wado_in(work.path())
        .args(["run", "main.wado"])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8(stderr).unwrap();
    let warning = "warning: core:process: `setsid` exited with status 1 after the sandbox refused it leaving its process group";
    assert_eq!(stderr.matches(warning).count(), 1, "{stderr}");
}

/// `--process-trace` names a file the sandbox refused a child, and the grant
/// that would let it through; without it, `cat`'s failure is all there is.
#[cfg(target_os = "linux")]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "the sandbox judges a path where its links lead"
)]
fn test_run_process_trace_names_a_refused_file_and_its_grant() {
    if sandbox::availability() != sandbox::Availability::Available {
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().canonicalize().unwrap().join("secret.txt");
    std::fs::write(&secret, "secret").unwrap();
    std::fs::write(
        work.path().join("main.wado"),
        "use { args, Environment } from \"core:cli\";\nuse { Command, Process } from \"core:process\";\n\nexport fn run() with (Environment, Process) {\n    let _ = Command::new(\"cat\").arg(args()[0]).status();\n}\n",
    )
    .unwrap();
    let path = secret.display();
    wado_in(work.path())
        .args(["run", "--process-trace", "main.wado"])
        .arg(&secret)
        .assert()
        .success()
        .stderr(predicate::str::contains(format!(
            "warning: core:process: `cat` exited with status 1 after the sandbox refused it reading {path}\nhelp: let a child read {path} with `--process-read {path}`"
        )));
    wado_in(work.path())
        .args(["run", "main.wado"])
        .arg(&secret)
        .assert()
        .success()
        .stderr(predicate::str::contains("core:process").not());
}

#[test]
fn test_run_unavailable_spawning_names_its_fix() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("main.wado"),
        "use { cmd, Process } from \"core:process\";\n\nexport fn run() with Process {\n    let _ = cmd`true`.status();\n}\n",
    )
    .unwrap();
    wado_in(tmp.path())
        .args(["run", "--deny-process", "main.wado"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains(
                "core:process is unavailable: spawning is turned off by --deny-process",
            )
            .and(predicate::str::contains(
                "help: run without `--deny-process`",
            ))
            .and(predicate::str::contains(
                "help: a guest that can do without spawning asks `availability()` first",
            )),
        );
}

#[test]
fn test_run_process_read_takes_an_existing_path_and_a_spawning_guest() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("missing");
    wado()
        .args(["run", "--process-read"])
        .arg(&missing)
        .arg("example/hello.wado")
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!(
            "--process-read {}: ",
            missing.display()
        )));
    for flags in [
        ["--deny-process", "--process-read"],
        ["--process-read", "--deny-process"],
    ] {
        let mut cmd = wado();
        cmd.arg("run");
        for flag in flags {
            cmd.arg(flag);
            if flag == "--process-read" {
                cmd.arg(tmp.path());
            }
        }
        cmd.arg("example/hello.wado")
            .assert()
            .failure()
            .stderr(predicate::str::contains("which --deny-process forbids"));
    }
    wado()
        .args([
            "run",
            "--deny-process",
            "--deny-process",
            "example/hello.wado",
        ])
        .assert()
        .success();
}

#[test]
fn test_test_runs_a_file_named_twice_once() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("twice_test.wado");
    std::fs::write(
        &main,
        "test \"a\" {\n    assert 1 == 1;\n}\n\ntest \"b\" {\n    assert 2 == 2;\n}\n",
    )
    .unwrap();
    wado()
        .arg("test")
        .arg(tmp.path())
        .arg(&main)
        .assert()
        .success()
        .stdout(predicate::str::contains("2 passed, 0 failed"));
}

#[test]
fn test_test_never_caches_a_file_taking_input_at_run_time() {
    // What it receives at run time is no input its compile recorded.
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("random_test.wado");
    std::fs::write(
        &main,
        "use secure_random from \"core:secure_random\";\n\ntest \"draws\" {\n    assert secure_random::bytes(4).len() == 4;\n}\n",
    )
    .unwrap();
    for _ in 0..2 {
        wado()
            .args(["test"])
            .arg(&main)
            .assert()
            .success()
            .stdout(predicate::str::contains("cached:").not());
    }
}

#[test]
fn test_test_explains_why_a_file_missed_the_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main_test.wado");
    let helper = tmp.path().join("helper.wado");
    std::fs::write(
        &main,
        "use { g } from \"./helper.wado\";\n\ntest \"t\" {\n    assert g() == 1;\n}\n",
    )
    .unwrap();
    std::fs::write(&helper, "pub fn g() -> i32 {\n    return 1;\n}\n").unwrap();
    let explain = || {
        wado()
            .args(["test", "--explain-cache"])
            .arg(&main)
            .assert()
            .success()
    };

    explain()
        .stderr(predicate::str::contains("test cache: binary "))
        .stderr(predicate::str::contains("main_test.wado: missed: no entry"));
    std::fs::write(&helper, "pub fn g() -> i32 {\n    return 2 - 1;\n}\n").unwrap();
    explain()
        .stderr(predicate::str::is_match("main_test.wado: missed: .*helper.wado changed").unwrap());
    explain()
        .stdout(predicate::str::contains("cached:  1 files"))
        .stderr(predicate::str::contains("missed").not());
}

#[test]
fn test_test_explains_why_a_file_was_not_cached() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("random_test.wado");
    std::fs::write(
        &main,
        "use secure_random from \"core:secure_random\";\n\ntest \"draws\" {\n    assert secure_random::bytes(4).len() == 4;\n}\n",
    )
    .unwrap();
    wado()
        .args(["test", "--explain-cache"])
        .arg(&main)
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "random_test.wado: not stored: imports wasi:random/random",
        ));
}

#[test]
fn test_test_explains_a_file_that_failed_to_compile() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("broken_test.wado");
    std::fs::write(&main, "test \"t\" {\n    assert undefined_name;\n}\n").unwrap();
    wado()
        .args(["test", "--explain-cache"])
        .arg(&main)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "broken_test.wado: not stored: it failed to compile",
        ));
}

/// A variable a compile read may hold a secret, and the explanation lands in
/// CI logs.
#[test]
fn test_test_explains_a_changed_variable_without_its_value() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("param_test.wado");
    std::fs::write(
        &main,
        "#[param(from_env = \"EXPLAIN_TEST_TOKEN\")]\nglobal TOKEN: String = \"\";\n\ntest \"t\" {\n    assert TOKEN.len() >= 0;\n}\n",
    )
    .unwrap();
    let run = |value: &str| {
        wado()
            .args(["test", "--explain-cache"])
            .arg(&main)
            .env("EXPLAIN_TEST_TOKEN", value)
            .assert()
            .success()
    };
    run("first-secret");
    run("second-secret")
        .stderr(predicate::str::contains("$EXPLAIN_TEST_TOKEN changed"))
        .stderr(predicate::str::contains("secret").not());
}

/// A wrapper adds the flag to whatever run it makes, a coverage run included,
/// so the flag must not decide whether a run succeeds.
#[test]
fn test_test_explains_a_run_that_uses_no_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main_test.wado");
    std::fs::write(&main, "test \"t\" {\n    assert true;\n}\n").unwrap();
    wado()
        .args(["test", "--explain-cache", "--no-run"])
        .arg(&main)
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "test cache: off: this run neither reads nor records results",
        ));
}

#[test]
fn test_test_unexpectedly_passed_todo_says_what_the_mark_meant() {
    wado_test()
        .args(["wado-cli/tests/fixtures/test_todo_unexpected_pass.wado"])
        .assert()
        .failure()
        .stdout(predicate::str::contains(
            "marked #[TODO] (expected to fail until the feature works), but it passed: \
             remove #[TODO] so it runs as a regular test",
        ))
        .stdout(predicate::str::contains("unexpectedly passed"))
        .stdout(predicate::str::contains("resolved").not());
}

#[test]
fn test_test_unexpectedly_passed_todo_in_tap() {
    wado_test()
        .args([
            "--format",
            "tap",
            "wado-cli/tests/fixtures/test_todo_unexpected_pass.wado",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("# TODO unexpectedly passed"))
        .stdout(predicate::str::contains("resolved").not());
}

#[test]
fn test_test_unexpectedly_passed_todo_in_a_todo_module_points_at_the_module() {
    wado_test()
        .args(["wado-cli/tests/fixtures/test_todo_module_unexpected_pass.wado"])
        .assert()
        .failure()
        .stdout(predicate::str::contains(
            "its module is #![TODO] (every test expected to fail until the feature works), \
             but this test passed: replace #![TODO] with #[TODO] on each test that still fails",
        ))
        .stdout(predicate::str::contains("remove #[TODO]").not());
}

#[test]
fn test_test_trap_names_its_reason() {
    // The reason is the cause under wasmtime's backtrace context: a plain
    // `Display` leaves it out, and `Debug` adds the host's own backtrace.
    wado_test()
        .args(["wado-cli/tests/fixtures/test_trap.wado"])
        .env("RUST_BACKTRACE", "1")
        .assert()
        .failure()
        .stdout(predicate::str::contains("integer divide by zero"))
        .stdout(predicate::str::contains("Stack backtrace").not());
}

#[test]
fn test_test_heartbeat_is_default_and_reports_failure_immediately() {
    // `heartbeat` is the default `--format`: no per-file `Compiled`/`Loaded`
    // log lines and no per-test `ok`/`FAILED` lines (that's `verbose`
    // territory) — but a failing test still gets its own `not ok` line,
    // not just a buried count in the final summary.
    wado_test()
        .args(["wado-cli/tests/fixtures/test_fail.wado"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("not ok"))
        .stdout(predicate::str::contains("failing"))
        .stdout(predicate::str::contains("1 passed, 1 failed"))
        .stdout(predicate::str::contains("Compiled").not())
        .stdout(predicate::str::contains("Running tests in").not());
}

#[test]
fn test_test_heartbeat_discards_output_from_passing_tests() {
    // A passing test's own stdout is captured (not left to race directly
    // onto the real stdout — see `runtime::create_test_store`); heartbeat
    // discards it since there's nothing that needs attention.
    wado_test()
        .args(["wado-cli/tests/fixtures/test_stdout.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from the test body").not());
}

#[test]
fn test_test_heartbeat_shows_captured_stderr_on_failure() {
    // A failing test's captured stderr is attached to its immediate
    // failure notice — not just discarded like a passing test's output.
    wado_test()
        .args(["wado-cli/tests/fixtures/test_fail.wado"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("stderr:"))
        .stdout(predicate::str::contains("this should fail"));
}

#[test]
fn test_test_verbose_shows_captured_stdout_inline() {
    // verbose is a full transcript: a passing test's own stdout prints
    // right under its `ok` line, in order, instead of being discarded or
    // racing directly onto the real stdout.
    wado_test()
        .args([
            "--format",
            "verbose",
            "wado-cli/tests/fixtures/test_stdout.wado",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("ok   prints and passes"))
        .stdout(predicate::str::contains("stdout:"))
        .stdout(predicate::str::contains("hello from the test body"));
}

#[test]
fn test_test_report_fuel_joins_the_duration() {
    wado_test()
        .args([
            "--format",
            "verbose",
            "--report-fuel",
            "wado-cli/tests/fixtures/test_stdout.wado",
        ])
        .assert()
        .success()
        .stdout(predicate::str::is_match(r"ok   prints and passes \(\S+, fuel \d+\)").unwrap());
}

/// The digest stays quiet about a passing test, but not about a reading the
/// run asked for.
#[test]
fn test_test_heartbeat_shows_a_passing_tests_fuel() {
    wado_test()
        .args(["--report-fuel", "wado-cli/tests/fixtures/test_stdout.wado"])
        .assert()
        .success()
        .stdout(
            predicate::str::is_match(r"ok +\S+ :: prints and passes \(\S+, fuel \d+\)").unwrap(),
        );
}

#[test]
fn test_test_tap_renders_captured_output_as_comments_or_yaml_fields() {
    // TAP allows arbitrary `#` comments, so a passing test's captured
    // stdout renders as one; a failing test's captured stderr instead
    // becomes a `stderr:` field in the same YAML block as `message:`,
    // since that's the one place TAP already gathers rich diagnostics.
    wado_test()
        .args([
            "--format",
            "tap",
            "wado-cli/tests/fixtures/test_stdout.wado",
            "wado-cli/tests/fixtures/test_fail.wado",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("# stdout:"))
        .stdout(predicate::str::contains("# hello from the test body"))
        .stdout(predicate::str::contains("stderr: |"))
        .stdout(predicate::str::contains("this should fail"));
}

#[test]
fn test_test_heartbeat_reports_skip_for_files_without_test_blocks() {
    // A file with zero `test` blocks still compiles and loads; the
    // `skip` axis (not silently folded into `load: N ok`) is how a
    // developer notices "this file has no tests" rather than assuming
    // it was covered.
    wado_test()
        .args([
            "wado-cli/tests/fixtures/test_no_test_blocks.wado",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "skip:    1 files (no test blocks)",
        ))
        .stdout(predicate::str::contains("2 passed, 0 failed"));
}

#[test]
fn test_test_tap_format_produces_a_tap14_document() {
    // `--format tap`: a leading version + plan (file count, known
    // upfront), one top-level Test Point per file — `# SKIP` for a
    // file with no `test` blocks, a `# Subtest:` block (with its own
    // leading plan) for a file with tests, and diagnostics as a YAML
    // block under a failing Test Point.
    wado_test()
        .args([
            "--format",
            "tap",
            "wado-cli/tests/fixtures/test_no_test_blocks.wado",
            "wado-compiler/tests/fixtures/test_decl.wado",
            "wado-cli/tests/fixtures/test_fail.wado",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("TAP version 14"))
        .stdout(predicate::str::contains("1..3"))
        .stdout(predicate::str::contains(
            "ok - ./wado-cli/tests/fixtures/test_no_test_blocks.wado # SKIP no test blocks",
        ))
        .stdout(predicate::str::contains(
            "# Subtest: ./wado-compiler/tests/fixtures/test_decl.wado",
        ))
        .stdout(predicate::str::contains(
            "not ok - ./wado-cli/tests/fixtures/test_fail.wado",
        ))
        .stdout(predicate::str::contains("      ---"))
        .stdout(predicate::str::contains("      message: |"))
        // The final summary carries the same compile/load/execute [cpu: …]
        // timing as `verbose`, as `#` comments (TAP allows arbitrary data
        // there) — not just the pass/fail counts.
        .stdout(predicate::str::contains("compile: 3 ok, 0 failed  [cpu:"));
}

#[test]
fn test_test_filter_keeps_matching_path() {
    // `*` stays inside one path component; `**` spans directories.
    wado_test()
        .args([
            "--filter",
            "**/test_decl.wado",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("2 passed, 0 failed"));
}

#[test]
fn test_test_filter_repeatable_keeps_union_of_matches() {
    // `--filter` is repeatable: a path is kept when any pattern matches.
    wado_test()
        .args([
            "--filter",
            "**/test_decl.wado",
            "--filter",
            "**/never_matches.wado",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("2 passed, 0 failed"));
}

#[test]
fn test_test_compile_failure_reported_on_compile_axis() {
    // A file that fails to compile must (a) not abort the run, (b) be reported
    // on the `compile` axis, and (c) cause a non-zero exit. The peer file
    // still compiles and its passing test still runs.
    wado_test()
        .args([
            "--format",
            "verbose",
            "wado-cli/tests/fixtures/test_compile_error.wado",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("compile: 1 ok, 1 failed"))
        .stdout(predicate::str::contains("test:    2 passed, 0 failed"))
        .stdout(predicate::str::contains("compile failures:"))
        .stdout(predicate::str::contains(
            "wado-cli/tests/fixtures/test_compile_error.wado",
        ))
        .stdout(predicate::str::contains("type mismatch"));
}

#[test]
fn test_test_heartbeat_recaps_compile_failures_at_end() {
    wado_test()
        .args([
            "wado-cli/tests/fixtures/test_compile_error.wado",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("compile: 1 ok, 1 failed"))
        .stdout(predicate::str::contains("compile failures:"))
        .stdout(predicate::str::contains(
            "wado-cli/tests/fixtures/test_compile_error.wado",
        ))
        .stdout(predicate::str::contains("type mismatch"));
}

#[test]
fn test_test_tap_recaps_compile_failures_at_end() {
    wado_test()
        .args([
            "--format",
            "tap",
            "wado-cli/tests/fixtures/test_compile_error.wado",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::is_match(r"#.*compile: 1 ok, 1 failed").unwrap())
        .stdout(predicate::str::is_match(r"#.*compile failures:").unwrap())
        .stdout(predicate::str::contains(
            "wado-cli/tests/fixtures/test_compile_error.wado",
        ))
        .stdout(predicate::str::contains("type mismatch"));
}

#[test]
fn test_test_heartbeat_recaps_failed_tests_at_end() {
    wado_test()
        .args([
            "wado-cli/tests/fixtures/test_fail.wado",
            "wado-cli/tests/fixtures/test_todo_unexpected_pass.wado",
        ])
        .assert()
        .failure()
        .stdout(
            predicate::str::is_match(
                r"(?s)test:    1 passed, 1 failed.*\ntest failures:\n    \./wado-cli/tests/fixtures/test_fail\.wado :: failing\n\nunexpectedly passed TODO tests:\n    \./wado-cli/tests/fixtures/test_todo_unexpected_pass\.wado :: passes although marked\n",
            )
            .unwrap(),
        );
}

#[test]
fn test_test_tap_recaps_failed_tests_at_end() {
    wado_test()
        .args([
            "--format",
            "tap",
            "wado-cli/tests/fixtures/test_fail.wado",
            "wado-cli/tests/fixtures/test_todo_unexpected_pass.wado",
        ])
        .assert()
        .failure()
        .stdout(
            predicate::str::is_match(
                r"(?s)# \S+ test:    1 passed, 1 failed.*\n# \S+ test failures:\n# \S+     \./wado-cli/tests/fixtures/test_fail\.wado :: failing\n# \S+ unexpectedly passed TODO tests:\n# \S+     \./wado-cli/tests/fixtures/test_todo_unexpected_pass\.wado :: passes although marked\n",
            )
            .unwrap(),
        );
}

#[test]
fn test_test_no_run_skips_phase_two() {
    // `--no-run` must (a) compile the file successfully — Phase 1 still
    // runs, which is where Kiln caches get refreshed; (b) skip the
    // wasmtime execution phase so the two tests in `test_decl.wado` do
    // not run; (c) exit 0. The compile axis shows 1 ok and the test
    // axis shows zero passes.
    wado_test()
        .args(["--no-run", "wado-compiler/tests/fixtures/test_decl.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("compile: 1 ok, 0 failed"))
        .stdout(predicate::str::contains("test:    0 passed, 0 failed"));
}

#[test]
fn test_test_no_run_surfaces_todo_compile_errors() {
    // A `#![TODO]` module whose expected compile error fires is
    // module-level TODO-pending. Under `--no-run` we can't observe
    // test-level TODO resolution, but the module-level outcome is
    // detectable at compile time and must stay visible — both as a
    // `todo: N pending` summary line and in the consolidated
    // `TODO tests:` section, matching the normal-run path's parity.
    wado_test()
        .args([
            "--no-run",
            "--format",
            "verbose",
            "wado-compiler/tests/fixtures/module_attr_todo_compile_error.wado",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("compile: 1 ok, 0 failed"))
        .stdout(predicate::str::contains("todo:    1 pending"))
        .stdout(predicate::str::contains(
            "wado-compiler/tests/fixtures/module_attr_todo_compile_error.wado",
        ))
        .stdout(predicate::str::contains("#![TODO] module"));
}

#[test]
fn test_test_filter_drops_non_matching_path() {
    // No path matches the pattern, so no test files remain to run.
    wado_test()
        .args([
            "--filter",
            "**/does_not_match.wado",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("No .wado files match --filter"));
}

#[test]
fn test_test_parallel_option() {
    // Test with explicit parallel count
    wado_test()
        .args(["-p", "2", "wado-compiler/tests/fixtures/test_decl.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("2 passed, 0 failed"));
}

#[test]
fn test_test_parallel_long_option() {
    // Test with long option
    wado_test()
        .args([
            "--parallel",
            "1",
            "wado-compiler/tests/fixtures/test_decl.wado",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("2 passed, 0 failed"));
}

#[test]
fn test_lib_facade_submodule_export_with_nested_records() {
    // A library's public API lives in a submodule as `export fn`, surfaced by a
    // `pub use` facade in the entry module. The `--lib` build must lower it as a
    // real CM export — including a return type that nests records inside a list,
    // which the lift/lower must resolve to the submodule-defined struct rather
    // than an i32 handle.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"doc\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "pub use { render, Doc, Node } from \"./render.wado\";\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src").join("render.wado"),
        "export struct Node { pub level: u8, pub text: String }\n\
         export struct Doc { pub html: String, pub nodes: List<Node> }\n\
         export fn render(s: String) -> Doc { return Doc { html: s, nodes: [Node { level: 1, text: s }] }; }\n",
    )
    .unwrap();

    // WIT surfaces the facade export, grouped into the package interface with
    // both records and the nested `list<node>`.
    wado_in(dir)
        .arg("wit")
        .arg("--lib")
        .assert()
        .success()
        .stdout(predicate::str::contains("interface doc {"))
        .stdout(predicate::str::contains("list<node>"))
        .stdout(predicate::str::contains("render: func(s: string) -> doc;"));

    // The build must reach codegen: the export adapter calls the submodule
    // function and lowers the nested list-of-records return without panicking.
    wado_in(dir).arg("build").arg("--lib").assert().success();
}

#[test]
fn test_lib_without_exports_is_rejected() {
    // A `--lib` with neither an `export fn` nor a public type exports nothing;
    // reject it rather than emit an empty library.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"empty\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "pub fn helper() -> i32 { return 0; }\n",
    )
    .unwrap();

    wado_in(dir)
        .arg("build")
        .arg("--lib")
        .assert()
        .failure()
        .stderr(predicate::str::contains("exports nothing"));
}

#[test]
fn test_lib_with_only_public_types_is_accepted() {
    // A data-model library (like `jade`) exposes only public types and no
    // `export fn`. Its component surface is those types, so `--lib` must build
    // it, not reject it as empty.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"model\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "pub struct Point { pub x: i32, pub y: i32 }\n",
    )
    .unwrap();

    wado_in(dir).arg("build").arg("--lib").assert().success();
}

const PUBLISHABLE_HEADER: &str = "[package]\nnamespace = \"acme\"\nname = \"pkg\"\nversion = \"0.1.0\"\ndescription = \"d\"\nrepository = \"https://x/y\"\nlicense = \"MIT\"\nauthors = [\"A\"]\nlib = \"src/lib.wado\"\n\n[registries]\ndefault = \"oci://ghcr.io\"\n";

#[test]
fn test_publish_dry_run_builds_without_pushing() {
    // `--dry-run` builds each world (proving it still compiles into a component)
    // but skips the OCI push, so it succeeds without wkg or credentials.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(dir.join("wado.toml"), PUBLISHABLE_HEADER).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "export fn ping() -> i32 { return 1; }\n",
    )
    .unwrap();

    wado_in(dir)
        .arg("publish")
        .arg("--dry-run")
        .assert()
        .success()
        .stderr(predicate::str::contains("dry-run"));
}

#[test]
fn test_publish_dry_run_catches_unpublishable_component() {
    // The dry run builds, so a `--lib` that exports nothing fails it — the
    // release-time failure the CI check is meant to surface at PR time.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(dir.join("wado.toml"), PUBLISHABLE_HEADER).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "pub fn helper() -> i32 { return 0; }\n",
    )
    .unwrap();

    wado_in(dir)
        .arg("publish")
        .arg("--dry-run")
        .assert()
        .failure()
        .stderr(predicate::str::contains("exports nothing"));
}

#[test]
fn test_publish_dry_run_reports_every_broken_world() {
    // The worlds build together, so a broken member does not hide another.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado-workspace.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.package]\nversion = \"0.1.0\"\nrepository = \"https://x/y\"\nnamespace = \"acme\"\nlicense = \"MIT\"\nauthors = [\"A\"]\n\n[registries]\ndefault = \"oci://ghcr.io\"\n",
    )
    .unwrap();
    for member in ["a", "b"] {
        let src = dir.join(member).join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            dir.join(member).join("wado.toml"),
            format!(
                "[package]\nname = \"{member}\"\ndescription = \"d\"\nlib = \"src/lib.wado\"\n"
            ),
        )
        .unwrap();
        std::fs::write(
            src.join("lib.wado"),
            "pub fn helper() -> i32 { return 0; }\n",
        )
        .unwrap();
    }

    wado_in(dir)
        .arg("publish")
        .arg("--dry-run")
        .assert()
        .failure()
        .stderr(predicate::str::contains("exports nothing").count(2));
}

/// Run from a directory of a workspace that is no member, publish names the
/// workspace root to run from.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "the CLI starts from getcwd, which names the directory where its links lead"
)]
fn test_publish_outside_a_member_names_the_workspace_root() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado-workspace.toml"),
        "[workspace]\nmembers = [\"a\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("tools")).unwrap();

    wado_in(&dir.join("tools"))
        .arg("publish")
        .arg("--dry-run")
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!(
            "run `wado publish` from its root:\n  {}",
            dir.canonicalize().unwrap().display()
        )));
}

#[test]
fn test_lib_duplicate_export_name_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"dup\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "pub use { f } from \"./a.wado\";\npub use { g } from \"./b.wado\";\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src").join("a.wado"),
        "export fn f(s: String) -> String { return s; }\nexport fn dup(s: String) -> String { return s; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src").join("b.wado"),
        "export fn g(s: String) -> String { return s; }\nexport fn dup(s: String) -> String { return s; }\n",
    )
    .unwrap();

    wado_in(dir)
        .arg("build")
        .arg("--lib")
        .assert()
        .failure()
        .stderr(predicate::str::contains("two functions named `dup`"));
}

/// An `internal` type is published into the CM interface so an export naming it
/// resolves, but it is not the library's API, so it cannot be what a `--lib`
/// offers its consumers.
#[test]
fn test_lib_with_only_internal_submodule_types_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"inner\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("geom.wado"),
        "internal struct Point { internal x: i32 }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "use { Point } from \"./geom.wado\";\npub fn helper() -> i32 { return 0; }\n",
    )
    .unwrap();

    wado_in(dir)
        .arg("build")
        .arg("--lib")
        .assert()
        .failure()
        .stderr(predicate::str::contains("exports nothing"));
}

/// An `internal` type can never be published, since `export` implies `pub` and
/// `export use` cannot widen, so one a published type holds is refused.
#[test]
fn test_lib_refuses_an_internal_type_held_by_a_published_one() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"vis\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("geom.wado"),
        "internal struct Point { internal x: i32, internal y: i32 }\n\
         export struct Marker { pub at: Point }\n\
         impl Marker {\n\
         pub fn new() -> Marker { return Marker { at: Point { x: 0, y: 0 } }; }\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "use { Marker } from \"./geom.wado\";\n\
         export fn origin() -> Marker { return Marker::new(); }\n",
    )
    .unwrap();

    wado_in(dir)
        .arg("build")
        .arg("--lib")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "`Point` in return type of `origin` is not published",
        ));
}

#[test]
fn test_lib_duplicate_type_name_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(
        dir.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"dup\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src").join("lib.wado"),
        "pub use { f } from \"./a.wado\";\npub use { g } from \"./b.wado\";\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src").join("a.wado"),
        "export struct Node { pub v: String }\nexport fn f(s: String) -> Node { return Node { v: s }; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src").join("b.wado"),
        "export struct Node { pub v: String }\nexport fn g(s: String) -> Node { return Node { v: s }; }\n",
    )
    .unwrap();

    wado_in(dir)
        .arg("build")
        .arg("--lib")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "type `Node` is defined in acme:dup@0.1.0/src/a.wado and acme:dup@0.1.0/src/b.wado",
        ));
}

/// A path an `internal(…)` names is looked up and never read, and removing its
/// file raises a warning.
#[test]
fn a_file_only_looked_up_decides_a_cached_pass() {
    let tmp = tempfile::tempdir().unwrap();
    let named = tmp.path().join("named.wado");
    fs::write(&named, "").unwrap();
    fs::write(
        tmp.path().join("prog.wado"),
        "internal(\"./named.wado\") fn one() -> i32 { return 1; }\n\
         test { assert one() == 1; }\n",
    )
    .unwrap();
    let test = || {
        wado_in(tmp.path())
            .args(["test", "prog.wado"])
            .assert()
            .success()
    };
    let hit = "cached:  1 files";
    test();
    test().stdout(predicate::str::contains(hit));
    fs::remove_file(&named).unwrap();
    test().stdout(predicate::str::contains(hit).not());
}
