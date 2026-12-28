//! A generator that uses a generator, end to end: `wado run` over a project
//! whose generator's own source imports a module Kiln produces.
//!
//! The e2e fixtures (`kiln_generator_uses_a_generator`,
//! `kiln_nested_clause_names_a_build_dependency`, `kiln_generator_cycle`) state
//! the same rules through the harness's own provider. These run `wado`'s: its
//! nickname resolution and its cycle check are code of its own.
//!
//! See WEP 2026-04-12 §"A generator may use a generator".

use std::collections::BTreeMap;
use std::path::Path;

use crate::common::{project_root, wado_in};

/// A fixture project copied out of the tree, so a test may edit its sources
/// and so no build output lands beside them.
fn fixture(name: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    copy_dir(
        &project_root().join("wado-cli/tests/fixtures").join(name),
        tmp.path(),
    );
    tmp
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn run_project(root: &Path) -> std::process::Output {
    wado_in(root)
        .args(["run", "src/main.wado"])
        .output()
        .expect("wado run")
}

#[test]
fn editing_the_innermost_input_rebuilds_the_generator() {
    let project = fixture("kiln_nested");
    assert!(run_project(project.path()).status.success(), "first build");

    // The generated module is an input to the outer generator, so what it was
    // generated from reaches the outer generator's identity.
    std::fs::write(project.path().join("src/value.txt"), "7\n").unwrap();

    let out = run_project(project.path());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "rebuild after editing the innermost input:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("model 7"),
        "editing what the inner generator reads must rebuild the outer one, got: {stdout}"
    );
}

/// A generator's own clause may name a `[build-dependencies]` nickname, whose
/// path is spelled against the project root while the clause resolves against
/// the generator's own directory.
#[test]
fn a_nested_clause_resolves_a_build_dependency_nickname() {
    let project = fixture("kiln_nested_build_dep");

    let out = run_project(project.path());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "a nested `lib:` specifier must resolve:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("model 99"),
        "the nickname-resolved generator must produce the value, got: {stdout}"
    );
}

#[test]
fn a_generator_cycle_is_reported_naming_the_invocations() {
    let project = fixture("kiln_nested_cycle");

    let out = run_project(project.path());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a generator cycle must stop the build"
    );
    assert!(
        stderr.contains("cycle") && stderr.contains("cyclic.wado"),
        "the cycle must be reported naming the generator in it, got: {stderr}"
    );
}

/// A generator shipped as its own package names its dependencies in its own
/// manifest, so a nested clause resolves against the generator's project rather
/// than the consumer's. The consumer here declares no build-dependency at all.
#[test]
fn a_nested_clause_resolves_against_the_generators_own_package() {
    let project = fixture("kiln_nested_own_package");

    let out = run_project(project.path());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "a generator's own `[build-dependencies]` must resolve:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("model 7"),
        "the generator's own dependency must produce the value, got: {stdout}"
    );
}

/// A second anchor would give one schema two identities and two output trees,
/// and a generated file only one of the two routes can satisfy.
#[test]
fn a_nested_invocation_writes_into_the_one_package_tree() {
    let project = fixture("kiln_nested");
    assert!(run_project(project.path()).status.success(), "first build");

    let mut trees = Vec::new();
    collect_kiln_trees(project.path(), project.path(), &mut trees);
    assert_eq!(trees, ["build/kiln"], "one anchor, one tree");
}

/// A build in no package stands on its entry's directory, so a generator beside
/// the entry is in the build's own tree, however the entry was named: its
/// clause keeps the `output_dir` it gives.
#[test]
fn a_generator_beside_a_relatively_named_entry_keeps_its_output_dir() {
    let project = fixture("kiln_nested");
    std::fs::remove_file(project.path().join("wado.toml")).unwrap();
    write_inner_output_into_gen(project.path());

    let src = project.path().join("src");
    wado_in(&src).args(["run", "main.wado"]).assert().success();
    assert!(src.join("gen/value.wado").exists());
}

/// What a generator's own clause makes is seen from the build's root, so one
/// run that uses the generator from two roots compiles it for each.
#[test]
fn one_run_compiles_a_nested_generator_for_each_build_root() {
    let tmp = tempfile::tempdir().unwrap();
    let write = |path: &str, content: &str| {
        let path = tmp.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        "shared/inner.wado",
        r#"use { Error, OutputFile, Request, Response } from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> {
    let files: List<OutputFile> = [
        OutputFile {
            path: "value.wado",
            content: `${req.origin().header()}pub fn seen() -> String { return "${req.primary.path}"; }\n`,
            is_entry: true,
        },
    ];
    return Result::Ok(Response { files });
}
"#,
    );
    write(
        "shared/outer.wado",
        r#"use { Error, OutputFile, Request, Response } from "core:kiln";
use { seen } from "./value.txt" with { generator: { module: "./inner.wado" } };

export fn generate(req: Request) -> Result<Response, Error> {
    let files: List<OutputFile> = [
        OutputFile {
            path: "model.wado",
            content: `${req.origin().header()}pub fn seen_from_root() -> String { return "${seen()}"; }\n`,
            is_entry: true,
        },
    ];
    return Result::Ok(Response { files });
}
"#,
    );
    write("shared/value.txt", "1\n");
    write("shared/model.spec", "\n");
    for [test, shared] in [["a/a_test.wado", ".."], ["b/c/c_test.wado", "../.."]] {
        write(
            test,
            &format!(
                r#"use {{ seen_from_root }} from "{shared}/shared/model.spec"
    with {{ generator: {{ module: "{shared}/shared/outer.wado" }} }};

test {{
    assert seen_from_root() == "{shared}/shared/value.txt";
}}
"#
            ),
        );
    }

    wado_in(tmp.path()).args(["test"]).assert().success();
}

/// A generator's clause names its files from the generator's own package, and
/// the module it makes is named as if made there, so the generator is one
/// whichever package's build compiles it.
#[test]
fn a_packaged_nested_generator_is_one_for_every_consumer() {
    let project = fixture("kiln_nested_own_package");
    let nested = project.path().join("deeper/consumer");
    std::fs::create_dir_all(nested.join("src")).unwrap();
    std::fs::write(
        nested.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"deeper\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(nested.join("src/model.spec"), "a model\n").unwrap();
    std::fs::write(
        nested.join("src/main.wado"),
        std::fs::read_to_string(project.path().join("src/main.wado"))
            .unwrap()
            .replace("../outer/", "../../../outer/"),
    )
    .unwrap();

    let builds = [project.path(), nested.as_path()].map(|root| {
        let out = run_project(root);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut files = BTreeMap::new();
        read_files(&root.join("build/kiln"), &mut files);
        files
    });
    let value = |files: &BTreeMap<String, Vec<u8>>| {
        let (path, content) = files
            .iter()
            .find(|(path, _)| path.ends_with("value.wado"))
            .expect("the inner generator's output");
        (path.clone(), String::from_utf8(content.clone()).unwrap())
    };
    let [first, second] = builds.each_ref().map(value);
    assert!(
        first.1.contains(r#"sources = ["./src/value.txt"]"#),
        "an input is named from the clause's package: {}",
        first.1
    );
    assert_eq!(first, second);

    assert_same_components(builds);
}

/// A module made for a generator that sits at its package's root is that
/// package's, not that of the package around it.
#[test]
fn a_nested_generator_at_its_package_root_is_free_of_what_encloses_it() {
    let project = fixture("kiln_nested_own_package");
    let outer = project.path().join("outer");
    for file in ["generator.wado", "value.txt"] {
        std::fs::rename(outer.join("src").join(file), outer.join(file)).unwrap();
    }
    edit(
        &outer.join("wado.toml"),
        "src/generator.wado",
        "generator.wado",
    );
    edit(
        &project.path().join("src/main.wado"),
        "outer/src/generator.wado",
        "outer/generator.wado",
    );

    // The generator then holds the name of the module made for it.
    std::fs::write(outer.join("value.txt"), "#file.len()\n").unwrap();

    let builds = ["0.1.0", "0.1.0-longer"].map(|version| {
        edit(&project.path().join("wado.toml"), "0.1.0", version);
        let tree = project.path().join("build/kiln");
        if tree.exists() {
            std::fs::remove_dir_all(&tree).unwrap();
        }
        assert!(run_project(project.path()).status.success(), "{version}");
        let mut files = BTreeMap::new();
        read_files(&tree, &mut files);
        files
    });
    assert_same_components(builds);
}

/// A generator's own build writes where the clause's `output_dir` says, and a
/// consumer's into the consumer's tree. A consumer tested in the same run is
/// held to its own module, so an edit reaches it.
#[test]
fn a_consumer_follows_an_edit_past_the_generators_own_output_dir() {
    let project = fixture("kiln_nested_own_package");
    let outer = project.path().join("outer/src");
    edit(
        &outer.join("generator.wado"),
        r#"module: "lib:inner""#,
        r#"module: "lib:inner", output_dir: "./gen""#,
    );
    std::fs::write(outer.join("model.spec"), "a model\n").unwrap();
    for (path, module) in [
        ("outer/src/own_test.wado", "./generator.wado"),
        ("src/main_test.wado", "../outer/src/generator.wado"),
    ] {
        std::fs::write(
            project.path().join(path),
            format!(
                r#"use {{ model }} from "./model.spec" with {{ generator: {{ module: "{module}" }} }};

test {{
    assert model() == 7;
}}
"#
            ),
        )
        .unwrap();
    }
    wado_in(project.path())
        .args(["test", "-p", "1"])
        .args(["outer/src/own_test.wado", "src/main_test.wado"])
        .assert()
        .success();
    assert!(outer.join("gen/value.wado").exists());

    std::fs::write(outer.join("value.txt"), "8\n").unwrap();
    let out = run_project(project.path());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("model 8"), "got: {stdout}");
}

/// Replaces `from`, which the file at `path` holds, with `to`.
fn edit(path: &Path, from: &str, to: &str) {
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.contains(from), "{} holds {from}", path.display());
    std::fs::write(path, text.replace(from, to)).unwrap();
}

/// Both `build/kiln` trees hold the one inner generator and the one outer.
fn assert_same_components(builds: [BTreeMap<String, Vec<u8>>; 2]) {
    let [first, second] = builds.map(|mut files| {
        files.retain(|path, _| path.starts_with("generators/"));
        files
    });
    assert_eq!(first.len(), 2, "the inner generator and the outer");
    assert!(
        first == second,
        "{:?} and {:?} hold the same components",
        first.keys(),
        second.keys()
    );
}

/// Every file under `dir`, by its path from there.
fn read_files(dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    fn read_under(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                read_under(root, &path, out);
            } else {
                let name = path.strip_prefix(root).unwrap().to_string_lossy();
                out.insert(name.into_owned(), std::fs::read(&path).unwrap());
            }
        }
    }
    read_under(dir, dir, out);
}

/// Gives the `kiln_nested` fixture's generator clause an `output_dir` of `./gen`.
fn write_inner_output_into_gen(project: &Path) {
    let outer = project.join("src/outer.wado");
    let source = std::fs::read_to_string(&outer).unwrap().replace(
        "generator: { module: \"./inner.wado\" },",
        "generator: { module: \"./inner.wado\", output_dir: \"./gen\" },",
    );
    std::fs::write(&outer, source).unwrap();
}

fn collect_kiln_trees(root: &Path, dir: &Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_dir() {
            continue;
        }
        if path.ends_with("build/kiln") {
            out.push(
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
            continue;
        }
        collect_kiln_trees(root, &path, out);
    }
}

/// `wado check` runs the pipeline and writes, as a build does, so it works on a
/// tree that has never been built. A route that only compared would report
/// every generated file as missing and then fail to read the one it needs.
#[test]
fn check_materializes_a_nested_generated_file_on_an_unbuilt_tree() {
    let project = fixture("kiln_nested");

    wado_in(project.path())
        .args(["check", "src/main.wado"])
        .assert()
        .success();

    let generated = std::fs::read_dir(project.path().join("build/kiln"))
        .expect("check wrote the kiln tree")
        .find_map(|e| std::fs::read_to_string(e.ok()?.path().join("value.wado")).ok())
        .expect("value.wado among the nested outputs");
    assert!(
        generated.contains("42"),
        "the innermost input must reach the generated module, got: {generated}"
    );
}

/// An edited input regenerates rather than failing: the overwrite is what the
/// edit asked for, so only an integrity finding gates the check.
#[test]
fn check_regenerates_after_an_edit_to_the_innermost_input() {
    let project = fixture("kiln_nested");
    assert!(run_project(project.path()).status.success(), "first build");

    std::fs::write(project.path().join("src/value.txt"), "7\n").unwrap();

    wado_in(project.path())
        .args(["check", "src/main.wado"])
        .assert()
        .success();
}
