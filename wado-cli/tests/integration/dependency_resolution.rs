//! End-to-end tests for `[dependencies]` resolution via bare-name `use`.
//!
//! Per WEP 2026-02-14 §"Module Resolution with Dependencies", a bare name
//! (no `:`, no `./`/`../`, no `http(s)://`) in a `use ... from "<name>"`
//! clause resolves against the `[dependencies]` table in `wado.toml`. The
//! dependency's entry is its `[package].lib` module; only `export` items are
//! visible to the consumer. For wado-to-wado source dependencies the CM world
//! is not observable — the consumer just imports the exported functions.
//!
//! This is a black-box test driving the real `wado` binary against a
//! self-contained two-package layout under a tempdir, which is the only place
//! that exercises the full vertical slice: manifest parse → `CompilerHost`
//! dependency mapping → loader `resolve_import` → compile/run.

use predicates::prelude::*;
use std::fs;
use std::path::Path;

use crate::common::{
    cache_registry_component, lock_registry_component, wado_in, write_app, write_library,
};

/// Lay out an `app` package that depends, via a relative `path` dependency,
/// on a sibling `greet` library package, and import `greet`'s exported
/// `hello` by its bare dependency name.
#[test]
fn path_dependency_resolves_via_bare_name_use() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    // Library package: entry is `[package].lib`; `export fn` is its API.
    let greet = root.join("greet");
    fs::create_dir_all(greet.join("src")).unwrap();
    fs::write(
        greet.join("wado.toml"),
        r#"[package]
namespace = "acme"
name = "greet"
version = "0.1.0"
lib = "src/lib.wado"
"#,
    )
    .unwrap();
    fs::write(
        greet.join("src/lib.wado"),
        r#"export fn hello() -> String {
    return "hello from greet";
}
"#,
    )
    .unwrap();

    // Application package: depends on `greet` by path, imports it by name.
    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        r#"[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"

[dependencies]
greet = { path = "../greet" }
"#,
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { hello } from "greet";

export fn run() with Stdout {
    println(hello());
}
"#,
    )
    .unwrap();

    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from greet"));

    // `wado check` must resolve bare-name dependencies too (same host-provided
    // dependency index as compile/run), not just `wado run`.
    wado_in(&app)
        .args(["check", "src/main.wado"])
        .assert()
        .success();

    // A module the `[world]` table does not name checks as a library: no world
    // entry point is required of it (issue #2059).
    wado_in(&greet)
        .args(["check", "src/lib.wado"])
        .assert()
        .success();
}

/// A registry dependency the lock pins is read from the cache by every tier,
/// the build one (`run`, `check`) and the offline one (`query`), with no
/// registry asked. One no lock pins is resolved against the registry, however
/// the cache holds a version of it.
#[test]
fn a_locked_registry_dependency_resolves_from_the_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("cache");
    cache_demo_lib(root, &cache, &["sha256:0123"]);

    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        r#"[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"

[registries]
default = "oci://ghcr.io"

[dependencies]
"acme:demo-lib" = { version = "^0.1" }
"#,
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { greet } from "acme:demo-lib";

export fn run() with Stdout {
    println(greet());
}
"#,
    )
    .unwrap();
    let pin = |integrity: &str| lock_registry_component(&app, "demo-lib", "0.1.2", integrity);
    let offline = |args: &[&str]| offline_in(&app, &cache, args);
    pin("sha256:0123");
    for args in [
        ["run", "src/main.wado"].as_slice(),
        &["check", "src/main.wado"],
        &["query", "diagnostics", "src/main.wado"],
    ] {
        offline(args).success();
    }

    fs::remove_file(app.join("wado.lock")).unwrap();
    offline(&["run", "--no-cache", "src/main.wado"])
        .failure()
        .stderr(predicates::str::contains("acme:demo-lib"));

    // The lock pins another digest of the version cached, as a tag republished
    // since leaves it. The cache holds no component of that digest, so it is
    // pulled: with no registry to reach, the run fails rather than run another.
    pin("sha256:0456");
    offline(&["run", "--no-cache", "src/main.wado"])
        .failure()
        .stderr(predicates::str::contains("fetching acme:demo-lib@0.1.2"));
}

const PINNED: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
const REPUBLISHED: &str = "sha256:2222222222222222222222222222222222222222222222222222222222222222";

/// An inline registry source is pinned by the digest its `use` writes, or else
/// by the one the package's lock records, which a build records where the
/// `use` writes it. A file in no package has no lock, so its `use` must write
/// the pin.
#[test]
fn an_inline_registry_source_is_pinned_by_its_digest() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("cache");
    // Two digests of one version, as a tag republished leaves them: what the
    // cache holds says nothing of which one to take.
    cache_demo_lib(root, &cache, &[PINNED]);
    cache_demo_lib_saying(root, &cache, &[REPUBLISHED], "hi from a republished tag");
    let written = demo_lib_main(&format!(", integrity: \"{PINNED}\""));
    let unwritten = demo_lib_main("");

    let script = root.join("script");
    fs::create_dir_all(&script).unwrap();
    fs::write(script.join("main.wado"), &written).unwrap();
    offline_in(&script, &cache, &["run", "main.wado"])
        .success()
        .stdout(predicates::str::contains("hi from the registry"));
    fs::write(script.join("main.wado"), &unwritten).unwrap();
    offline_in(&script, &cache, &["run", "--no-cache", "main.wado"])
        .failure()
        .stderr(predicates::str::contains("write its `integrity`"));

    let app = root.join("app");
    write_app(
        &app,
        "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n",
        &written,
    );
    offline_in(&app, &cache, &["run", "src/main.wado"]).success();
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(
        lock.contains("registry+oci://ghcr.io/acme:demo-lib") && lock.contains(PINNED),
        "{lock}"
    );

    fs::write(app.join("src/main.wado"), &unwritten).unwrap();
    lock_registry_component(&app, "demo-lib", "0.1.2", PINNED);
    offline_in(&app, &cache, &["run", "--no-cache", "src/main.wado"])
        .success()
        .stdout(predicates::str::contains("hi from the registry"));
}

/// `--locked` refuses a build that would change the lock, and `--offline` one
/// that would fetch; `--frozen` is the two. A build that needs neither runs
/// under both.
#[test]
fn the_reproducibility_flags_refuse_what_they_name() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("cache");
    cache_demo_lib(root, &cache, &[PINNED]);
    let app = root.join("app");
    write_app(
        &app,
        "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n",
        &demo_lib_main(&format!(", integrity: \"{PINNED}\"")),
    );
    let run = |flag: &str| offline_in(&app, &cache, &["run", "--no-cache", flag, "src/main.wado"]);

    for flag in ["--locked", "--frozen"] {
        run(flag)
            .failure()
            .stderr(predicates::str::contains("which --locked forbids"));
        assert!(!app.join("wado.lock").exists(), "{flag}");
    }
    run("--offline").success();
    assert!(app.join("wado.lock").exists());
    run("--frozen")
        .success()
        .stdout(predicates::str::contains("hi from the registry"));

    // The lock pins a digest the cache does not hold, so the build would pull it.
    fs::write(app.join("src/main.wado"), demo_lib_main("")).unwrap();
    lock_registry_component(&app, "demo-lib", "0.1.2", REPUBLISHED);
    run("--offline")
        .failure()
        .stderr(predicates::str::contains("--offline forbids fetching it"));
}

/// Under `--offline` a resolution takes each package the lock pins at its pin,
/// asking no registry for versions or digests, and what the cache holds is
/// read as usual: here a git dependency no lock pins yet, whose commit the
/// clone holds, resolves beside a registry one the lock pins.
#[test]
fn an_offline_resolution_takes_what_the_lock_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("cache");
    cache_demo_lib(root, &cache, &[PINNED]);
    let greet = root.join("greet");
    write_library(
        &greet,
        "greet",
        "pub fn hello() -> String {\n    return \"hi from git\";\n}\n",
    );
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .current_dir(&greet)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "greet"]);
    let sha = String::from_utf8(
        std::process::Command::new("git")
            .current_dir(&greet)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let source = format!(
        "git = \"file://{}\", ref = \"{}\"",
        greet.display(),
        sha.trim()
    );

    // A script in no package warms the clone.
    let script = root.join("script");
    fs::create_dir_all(&script).unwrap();
    fs::write(
        script.join("main.wado"),
        format!(
            "use {{ hello }} from \"lib:greet\" with {{ {} }};\nexport fn run() {{ hello(); }}\n",
            source.replace(" = ", ": ")
        ),
    )
    .unwrap();
    offline_in(&script, &cache, &["run", "main.wado"]).success();

    let app = root.join("app");
    write_app(
        &app,
        &format!(
            "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
             [registries]\ndefault = \"oci://ghcr.io\"\n\n\
             [dependencies]\n\"acme:demo-lib\" = {{ version = \"^0.1\" }}\n\
             \"lib:greet\" = {{ {source} }}\n"
        ),
        "use { println, Stdout } from \"core:cli\";\n\
         use { greet } from \"acme:demo-lib\";\nuse { hello } from \"lib:greet\";\n\n\
         export fn run() with Stdout {\n    println(`${greet()} / ${hello()}`);\n}\n",
    );
    lock_registry_component(&app, "demo-lib", "0.1.2", PINNED);
    offline_in(&app, &cache, &["run", "--offline", "src/main.wado"])
        .success()
        .stdout(predicates::str::contains(
            "hi from the registry / hi from git",
        ));
}

/// An inline source resolves in whichever module writes it, not only in the
/// entry.
#[test]
fn an_inline_source_in_a_module_the_entry_reaches_resolves() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("cache");
    cache_demo_lib(root, &cache, &[PINNED]);
    let script = root.join("script");
    fs::create_dir_all(&script).unwrap();
    fs::write(
        script.join("mid.wado"),
        format!(
            "use {{ greet }} from \"acme:demo-lib@0.1.2\" \
             with {{ registry: \"oci://ghcr.io\", integrity: \"{PINNED}\" }};\n\n\
             pub fn mid() -> String {{\n    return greet();\n}}\n"
        ),
    )
    .unwrap();
    fs::write(
        script.join("main.wado"),
        "use { println, Stdout } from \"core:cli\";\nuse { mid } from \"./mid.wado\";\n\n\
         export fn run() with Stdout {\n    println(mid());\n}\n",
    )
    .unwrap();
    offline_in(&script, &cache, &["run", "main.wado"])
        .success()
        .stdout(predicates::str::contains("hi from the registry"));
}

/// A package an inline source reaches from two packages keeps the inline
/// sources its own modules write, whichever site the build reaches first.
#[test]
fn a_package_two_inline_sources_reach_keeps_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("x"),
        "",
        "pub fn x() -> String {\n    return \"x\";\n}\n",
    );
    library(
        &root.join("c"),
        "",
        "use { x } from \"x\" with { path: \"../../x\" };\n\n\
         pub fn c() -> String {\n    return `c${x()}`;\n}\n",
    );
    library(
        &root.join("d"),
        "",
        "use { c } from \"c\" with { path: \"../../c\" };\n\n\
         pub fn d() -> String {\n    return `d${c()}`;\n}\n",
    );
    let script = root.join("script");
    fs::create_dir_all(&script).unwrap();
    fs::write(
        script.join("main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { c } from \"c\" with { path: \"../c\" };\n\
         use { d } from \"d\" with { path: \"../d\" };\n\n\
         export fn run() with Stdout {\n    println(`${c()} ${d()}`);\n}\n",
    )
    .unwrap();
    wado_in(&script)
        .args(["run", "main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("cx dcx"));
}

/// A package that one a relative import reaches declares resolves the inline
/// sources its own modules write.
#[test]
fn a_dependency_of_a_package_reached_by_path_keeps_its_inline_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("d"),
        "",
        "pub fn d() -> String {\n    return \"d\";\n}\n",
    );
    library(
        &root.join("c"),
        "",
        "use { d } from \"d\" with { path: \"../../d\" };\n\n\
         pub fn c() -> String {\n    return `c${d()}`;\n}\n",
    );
    library(
        &root.join("a"),
        "\"lib:c\" = { path = \"../c\" }\n",
        "use { c } from \"lib:c\";\n\n\
         pub fn a() -> String {\n    return `a${c()}`;\n}\n",
    );
    write_app(
        &root.join("app"),
        "",
        "use { println, Stdout } from \"core:cli\";\n\
         use { a } from \"../../a/src/lib.wado\";\n\n\
         export fn run() with Stdout {\n    println(a());\n}\n",
    );
    wado_in(&root.join("app"))
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("acd"));
}

/// A dependency that is a single file resolves the inline sources it writes.
#[test]
fn a_single_file_dependency_keeps_its_inline_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("greet"),
        "",
        "pub fn hello() -> String {\n    return \"hello from greet\";\n}\n",
    );
    fs::write(
        root.join("helper.wado"),
        "use { hello } from \"lib:greet\" with { path: \"./greet\" };\n\n\
         pub fn helper() -> String {\n    return hello();\n}\n",
    )
    .unwrap();
    write_app(
        &root.join("app"),
        "\n[dependencies]\n\"lib:helper\" = { path = \"../helper.wado\" }\n",
        "use { println, Stdout } from \"core:cli\";\n\
         use { helper } from \"lib:helper\";\n\n\
         export fn run() with Stdout {\n    println(helper());\n}\n",
    );
    wado_in(&root.join("app"))
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from greet"));
}

/// An inline `path` source names a package by its directory, relative to the
/// module that writes it, as a `use` of `./` resolves.
#[test]
fn an_inline_path_source_resolves_against_the_module_writing_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("greet"),
        "",
        "export fn hello() -> String {\n    return \"hello from greet\";\n}\n",
    );
    let script = root.join("script");
    fs::create_dir_all(script.join("sub")).unwrap();
    fs::write(
        script.join("sub/mid.wado"),
        "use { hello } from \"greet\" with { path: \"../../greet\" };\n\n\
         pub fn mid() -> String {\n    return hello();\n}\n",
    )
    .unwrap();
    fs::write(
        script.join("main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { hello } from \"greet\" with { path: \"../greet\" };\n\
         use { mid } from \"./sub/mid.wado\";\n\n\
         export fn run() with Stdout {\n    println(`${hello()} / ${mid()}`);\n}\n",
    )
    .unwrap();
    wado_in(&script)
        .args(["run", "main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "hello from greet / hello from greet",
        ));
    // The entry named from another directory writes the same paths.
    wado_in(root)
        .args(["run", "script/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "hello from greet / hello from greet",
        ));

    fs::write(
        script.join("main.wado"),
        "use { hello } from \"greet\" with { path: \"../greet\", ref: \"main\" };\n\n\
         export fn run() {\n    hello();\n}\n",
    )
    .unwrap();
    wado_in(&script)
        .args(["check", "main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("`path`"));
}

/// A module whose path from the entry's directory spells the entry as named
/// on the command line is still not the entry: its inline `path` joins its own
/// directory.
#[test]
fn a_module_spelled_as_the_entry_resolves_its_inline_path_from_its_own_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("greet"),
        "",
        "export fn hello() -> String {\n    return \"hello from greet\";\n}\n",
    );
    let script = root.join("script");
    fs::create_dir_all(script.join("script")).unwrap();
    fs::write(
        script.join("script/main.wado"),
        "use { hello } from \"greet\" with { path: \"../../greet\" };\n\n\
         pub fn inner() -> String {\n    return hello();\n}\n",
    )
    .unwrap();
    fs::write(
        script.join("main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { inner } from \"./script/main.wado\";\n\n\
         export fn run() with Stdout {\n    println(inner());\n}\n",
    )
    .unwrap();
    for entry in ["./script/main.wado", "script/main.wado"] {
        wado_in(root)
            .args(["run", entry])
            .assert()
            .success()
            .stdout(predicate::str::contains("hello from greet"));
    }
}

/// A package-wide check walks a member below the package root from the
/// member's directory, and still reads each dependency module where the
/// package root's index places it: the inline source one writes is acquired.
#[test]
fn a_package_wide_check_reaches_a_dependency_from_a_member_below_the_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("base"),
        "",
        "pub fn word() -> String {\n    return \"base\";\n}\n",
    );
    library(
        &root.join("greet"),
        "",
        "use { word } from \"lib:base\" with { path: \"../../base\" };\n\n\
         pub fn hello() -> String {\n    return word();\n}\n",
    );
    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [dependencies]\n\"lib:greet\" = { path = \"../greet\" }\n\n\
         [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n",
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { hello } from \"lib:greet\";\n\n\
         export fn run() with Stdout {\n    println(hello());\n}\n",
    )
    .unwrap();
    wado_in(&app).args(["check"]).assert().success();
}

/// One specifier written as a `path` source by one module and a registry
/// source by another names two packages, which one build cannot take both of.
#[test]
fn a_path_and_a_registry_source_for_one_specifier_are_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cache = root.join("wado-cache");
    let digest = &format!("sha256:{}", "0a".repeat(32));
    cache_demo_lib(root, &cache, &[digest]);
    let script = root.join("script");
    fs::create_dir_all(&script).unwrap();
    fs::write(
        script.join("other.wado"),
        format!(
            "use {{ greet }} from \"lib:demo\" with {{ registry: \"oci://ghcr.io\", \
             package: \"acme:demo-lib\", version: \"0.1.2\", integrity: \"{digest}\" }};\n\n\
             pub fn other() -> String {{\n    return greet();\n}}\n"
        ),
    )
    .unwrap();
    fs::write(
        script.join("main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { greet } from \"lib:demo\" with { path: \"../lib\" };\n\
         use { other } from \"./other.wado\";\n\n\
         export fn run() with Stdout {\n    println(`${greet()} / ${other()}`);\n}\n",
    )
    .unwrap();
    offline_in(&script, &cache, &["check", "main.wado"])
        .failure()
        .stderr(predicate::str::contains("names two sources"));
}

#[test]
fn a_module_in_no_package_resolves_its_inline_source_under_a_packaged_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("greet"),
        "",
        "export fn hello() -> String {\n    return \"hello from greet\";\n}\n",
    );
    fs::create_dir_all(root.join("loose")).unwrap();
    fs::write(
        root.join("loose/helper.wado"),
        "use { hello } from \"lib:greet\" with { path: \"../greet\" };\n\n\
         pub fn helper() -> String {\n    return hello();\n}\n",
    )
    .unwrap();
    let app = root.join("app");
    write_app(
        &app,
        "",
        "use { println, Stdout } from \"core:cli\";\n\
         use { helper } from \"../../loose/helper.wado\";\n\n\
         export fn run() with Stdout {\n    println(helper());\n}\n",
    );
    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello from greet"));
}

/// A program printing `acme:demo-lib`'s greeting, importing it inline from
/// `oci://ghcr.io` with `attributes` after the registry.
fn demo_lib_main(attributes: &str) -> String {
    format!(
        "use {{ println, Stdout }} from \"core:cli\";\n\
         use {{ greet }} from \"acme:demo-lib@0.1.2\" \
         with {{ registry: \"oci://ghcr.io\"{attributes} }};\n\n\
         export fn run() with Stdout {{\n    println(greet());\n}}\n"
    )
}

/// Build `acme:demo-lib` 0.1.2 under `root`, a component whose `greet` says
/// where it came from, and cache it under `cache` at each of `digests`, as a
/// fetch by each leaves it.
fn cache_demo_lib(root: &Path, cache: &Path, digests: &[&str]) {
    cache_demo_lib_saying(root, cache, digests, "hi from the registry");
}

/// [`cache_demo_lib`], whose `greet` returns `greeting`.
fn cache_demo_lib_saying(root: &Path, cache: &Path, digests: &[&str], greeting: &str) {
    let lib = root.join("lib");
    fs::create_dir_all(lib.join("src")).unwrap();
    fs::write(
        lib.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"demo-lib\"\nversion = \"0.1.2\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    fs::write(
        lib.join("src/lib.wado"),
        format!("export fn greet() -> String {{\n    return \"{greeting}\";\n}}\n"),
    )
    .unwrap();
    wado_in(&lib).args(["build", "--lib"]).assert().success();
    for digest in digests {
        cache_registry_component(
            cache,
            "demo-lib",
            "0.1.2",
            &lib.join("build/lib.wasm"),
            digest,
        );
    }
}

/// `wado` in `dir`, with `cache` as its dependency cache and no registry it
/// can reach.
fn offline_in(dir: &Path, cache: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    let unreachable = "http://127.0.0.1:1";
    wado_in(dir)
        .env("WADO_ROOT", cache)
        .env("HTTPS_PROXY", unreachable)
        .env("https_proxy", unreachable)
        .args(args)
        .assert()
}

/// The dependency's own modules resolve relative imports inside the
/// dependency package: `greet`'s lib `use`s a sibling helper.
#[test]
fn dependency_internal_relative_import_resolves() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let greet = root.join("greet");
    fs::create_dir_all(greet.join("src")).unwrap();
    fs::write(
        greet.join("wado.toml"),
        r#"[package]
namespace = "acme"
name = "greet"
version = "0.1.0"
lib = "src/lib.wado"
"#,
    )
    .unwrap();
    fs::write(
        greet.join("src/lib.wado"),
        r#"use { subject } from "./helper.wado";

export fn hello() -> String {
    return `hello ${subject()}`;
}
"#,
    )
    .unwrap();
    fs::write(
        greet.join("src/helper.wado"),
        r#"pub fn subject() -> String {
    return "world";
}
"#,
    )
    .unwrap();

    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        r#"[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"

[dependencies]
greet = { path = "../greet" }
"#,
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { hello } from "greet";

export fn run() with Stdout {
    println(hello());
}
"#,
    )
    .unwrap();

    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hello world"));
}

/// A declared path dependency whose package has no `[package].lib` is
/// reported precisely (not as a generic "invalid module path").
#[test]
fn dependency_without_lib_reports_precise_error() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    // greet declares a package but no `lib` entry.
    let greet = root.join("greet");
    fs::create_dir_all(greet.join("src")).unwrap();
    fs::write(
        greet.join("wado.toml"),
        r#"[package]
namespace = "acme"
name = "greet"
version = "0.1.0"
"#,
    )
    .unwrap();
    fs::write(
        greet.join("src/lib.wado"),
        "export fn hello() -> String { return \"hi\"; }\n",
    )
    .unwrap();

    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        r#"[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"

[dependencies]
greet = { path = "../greet" }
"#,
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        r#"use { hello } from "greet";

export fn run() {
    let _ = hello();
}
"#,
    )
    .unwrap();

    wado_in(&app)
        .args(["compile", "-o", "out.wasm", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("greet").and(
            predicate::str::contains("[package].lib").or(predicate::str::contains("declares no")),
        ));
}

/// A `lib:` alias no `[dependencies]` entry declares is reported as that, naming
/// the manifest it is missing from.
#[test]
fn an_undeclared_alias_names_the_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        "use { x } from \"lib:nothere\";\n\nexport fn run() {\n    x();\n}\n",
    )
    .unwrap();

    wado_in(&app)
        .args(["check", "src/main.wado"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains(
                "dependency 'lib:nothere' is not declared in [dependencies] of ",
            )
            .and(predicate::str::contains("app/wado.toml")),
        );
}

/// Write a package at `dir` whose `src/lib.wado` is `lib`, with the
/// `[dependencies]` lines in `deps`.
fn library(dir: &std::path::Path, deps: &str, lib: &str) {
    exporting_library(dir, &[], deps, lib);
}

/// [`library`], whose `[package].exports` lists `exports`.
fn exporting_library(dir: &std::path::Path, exports: &[&str], deps: &str, lib: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    let name = dir.file_name().unwrap().to_str().unwrap();
    let exports = exports
        .iter()
        .map(|e| format!("{e:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    fs::write(
        dir.join("wado.toml"),
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n\
             exports = [{exports}]\n\n[dependencies]\n{deps}"
        ),
    )
    .unwrap();
    fs::write(dir.join("src/lib.wado"), lib).unwrap();
}

/// A dependency's exported submodule is imported by `"<package>/<file>"`,
/// offers its `pub` items, resolves its own imports as a module of that
/// package, and is one module with the file its `lib` entry reaches.
#[test]
fn an_exported_file_is_imported_by_package_and_path() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("leaf"),
        "",
        "pub fn leaf() -> i32 { return 1; }\n",
    );
    let shapes = root.join("shapes");
    exporting_library(
        &shapes,
        &["src/point.wado"],
        "\"lib:leaf\" = { path = \"../leaf\" }\n",
        "pub use { Point } from \"./point.wado\";\n",
    );
    fs::write(
        shapes.join("src/point.wado"),
        "use { leaf } from \"lib:leaf\";\n\
         pub struct Point { pub x: i32 }\n\
         pub fn origin() -> Point { return Point { x: leaf() - 1 }; }\n",
    )
    .unwrap();
    library(
        &root.join("app"),
        "\"lib:shapes\" = { path = \"../shapes\" }\n",
        "use { Point } from \"lib:shapes\";\n\
         use { origin } from \"lib:shapes/src/point.wado\";\n\
         pub fn api() -> i32 { let p: Point = origin(); return p.x; }\n",
    );
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .success();
}

/// A file the allowlist does not name is refused at package granularity,
/// whether or not it is there, and a case-only mismatch names the entry.
#[test]
fn an_unlisted_file_is_refused_by_package() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let shapes = root.join("shapes");
    exporting_library(&shapes, &["src/Point.wado"], "", "pub fn f() {}\n");
    fs::write(shapes.join("src/Point.wado"), "pub fn g() {}\n").unwrap();
    fs::write(shapes.join("src/hidden.wado"), "pub fn h() {}\n").unwrap();
    let app = root.join("app");
    let check = |specifier: &str| {
        library(
            &app,
            "\"lib:shapes\" = { path = \"../shapes\" }\n",
            &format!("use {{ g }} from \"{specifier}\";\npub fn api() {{ g(); }}\n"),
        );
        wado_in(&app)
            .args(["check", "src/lib.wado"])
            .assert()
            .failure()
    };
    for file in ["src/hidden.wado", "src/missing.wado"] {
        check(&format!("lib:shapes/{file}")).stderr(predicate::str::contains(format!(
            "package `lib:shapes` exports no file `{file}`\n"
        )));
    }
    check("lib:shapes/src/point.wado").stderr(predicate::str::contains(
        "package `lib:shapes` exports no file `src/point.wado`; \
         it exports `src/Point.wado`, which differs in case",
    ));
    check("lib:other/src/Point.wado").stderr(predicate::str::contains(
        "dependency 'lib:other' is not declared in [dependencies] of ",
    ));
}

/// `#include_str` and `#include_bytes` name an exported file as `use` does, and
/// are refused at the package for an unlisted one.
#[test]
fn an_exported_file_is_included_by_package_and_path() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let assets = root.join("assets");
    exporting_library(&assets, &["data/greeting.txt"], "", "pub fn f() {}\n");
    fs::create_dir(assets.join("data")).unwrap();
    fs::write(assets.join("data/greeting.txt"), "hi from assets").unwrap();
    fs::write(assets.join("data/hidden.txt"), "hidden").unwrap();
    let app = root.join("app");
    let main = |include: &str| {
        fs::create_dir_all(app.join("src")).unwrap();
        fs::write(
            app.join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
             [dependencies]\n\"lib:assets\" = { path = \"../assets\" }\n",
        )
        .unwrap();
        fs::write(
            app.join("src/main.wado"),
            format!(
                "use {{ println, Stdout }} from \"core:cli\";\n\n\
                 export fn run() with Stdout {{\n    \
                 println(#include_str(\"{include}\"));\n    \
                 println(`${{#include_bytes(\"{include}\").len()}}`);\n}}\n"
            ),
        )
        .unwrap();
        wado_in(&app).args(["run", "src/main.wado"]).assert()
    };
    main("lib:assets/data/greeting.txt")
        .success()
        .stdout("hi from assets\n14\n");
    main("lib:assets/data/hidden.txt")
        .failure()
        .stderr(predicate::str::contains(
            "package `lib:assets` exports no file `data/hidden.txt`",
        ));
    main("lib:other/data/greeting.txt")
        .failure()
        .stderr(predicate::str::contains(
            "dependency 'lib:other' is not declared in [dependencies] of ",
        ));
}

/// A namespace may carry `-`, as a manifest name does.
#[test]
fn an_undeclared_hyphenated_namespace_names_the_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    library(
        &app,
        "",
        "use { f } from \"wado-lang:absent\";\npub fn api() { f(); }\n",
    );
    wado_in(&app)
        .args(["check", "src/lib.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "dependency 'wado-lang:absent' is not declared in [dependencies] of ",
        ));
}

/// A single-file dependency is its own package, with no manifest, even inside
/// another package's tree: that package's `[dependencies]` are not its own.
#[test]
fn a_single_file_dependency_declares_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("leaf"),
        "",
        "pub fn leaf() -> i32 { return 1; }\n",
    );
    let host = root.join("host");
    library(
        &host,
        "\"lib:leaf\" = { path = \"../leaf\" }\n",
        "pub fn h() {}\n",
    );
    fs::write(
        host.join("shared.wado"),
        "use { leaf } from \"lib:leaf\";\npub fn shared() -> i32 { return leaf(); }\n",
    )
    .unwrap();
    library(
        &root.join("app"),
        "\"lib:shared\" = { path = \"../host/shared.wado\" }\n",
        "use { shared } from \"lib:shared\";\npub fn api() -> i32 { return shared(); }\n",
    );
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "dependency 'lib:leaf' is not declared",
        ));
}

/// A dependency's file reached by a path is still its module, and resolves
/// against the dependency's `[dependencies]`.
#[test]
fn a_dependency_file_reached_by_path_resolves_against_its_package() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("leaf"),
        "",
        "pub fn leaf() -> i32 { return 1; }\n",
    );
    let mid = root.join("mid");
    library(
        &mid,
        "\"lib:leaf\" = { path = \"../leaf\" }\n",
        "pub fn m() {}\n",
    );
    fs::write(
        mid.join("src/part.wado"),
        "use { leaf } from \"lib:leaf\";\npub fn part() -> i32 { return leaf(); }\n",
    )
    .unwrap();
    library(
        &root.join("app"),
        "\"lib:mid\" = { path = \"../mid\" }\n",
        "use { part } from \"../../mid/src/part.wado\";\npub fn api() -> i32 { return part(); }\n",
    );
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .success();
}

/// A file of a package no manifest declares, reached by a path, resolves
/// against that package's `[dependencies]`, never its importer's.
#[test]
fn an_undeclared_package_file_resolves_against_its_own_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("leaf"),
        "",
        "pub fn leaf() -> i32 { return 1; }\n",
    );
    let mid = root.join("mid");
    let part = "use { leaf } from \"lib:leaf\";\npub fn part() -> i32 { return leaf(); }\n";
    let app_lib =
        "use { part } from \"../../mid/src/part.wado\";\npub fn api() -> i32 { return part(); }\n";
    library(
        &mid,
        "\"lib:leaf\" = { path = \"../leaf\" }\n",
        "pub fn m() {}\n",
    );
    fs::write(mid.join("src/part.wado"), part).unwrap();
    library(&root.join("app"), "", app_lib);
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .success();

    library(&mid, "", "pub fn m() {}\n");
    fs::write(mid.join("src/part.wado"), part).unwrap();
    library(
        &root.join("app"),
        "\"lib:leaf\" = { path = \"../leaf\" }\n",
        app_lib,
    );
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!(
            "dependency 'lib:leaf' is not declared in [dependencies] of {}",
            mid.join("wado.toml").canonicalize().unwrap().display()
        )));
}

/// A package an undeclared package shares with its importer is one package,
/// even where the entry is named through a symlink.
#[cfg(unix)]
#[test]
fn a_shared_dependency_is_one_package_through_a_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("real");
    library(
        &root.join("leaf"),
        "",
        "pub struct Token { pub v: i32 }\npub fn make() -> Token { return Token { v: 1 }; }\n",
    );
    let leaf = "\"lib:leaf\" = { path = \"../leaf\" }\n";
    let mid = root.join("mid");
    library(&mid, leaf, "pub fn m() {}\n");
    fs::write(
        mid.join("src/part.wado"),
        "use { Token } from \"lib:leaf\";\npub fn take(t: Token) -> i32 { return t.v; }\n",
    )
    .unwrap();
    library(
        &root.join("app"),
        leaf,
        "use { make } from \"lib:leaf\";\nuse { take } from \"../../mid/src/part.wado\";\n\
         pub fn api() -> i32 { return take(make()); }\n",
    );
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&root, &link).unwrap();
    wado_in(&root.join("app"))
        .args(["check"])
        .arg(link.join("app/src/lib.wado"))
        .assert()
        .success();
}

/// Write two checkouts of `acme:dep@0.1.0` under `root`: `dep`, and `fork`.
fn two_checkouts(root: &std::path::Path) {
    for dir in ["dep", "fork"] {
        library(&root.join(dir), "", "pub fn v() -> i32 { return 1; }\n");
    }
    let manifest = root.join("fork/wado.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("name = \"fork\"", "name = \"dep\"")).unwrap();
}

/// A checkout reached by a relative path claims its coordinate as a declared
/// one does, so a second checkout of a held coordinate is refused either way.
#[test]
fn a_second_checkout_reached_by_a_path_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    two_checkouts(root);
    library(
        &root.join("app"),
        "\"acme:dep\" = { path = \"../dep\" }\n",
        "use { v } from \"acme:dep\";\nuse { v as w } from \"../../fork/src/lib.wado\";\n\
         pub fn api() -> i32 { return v() + w(); }\n",
    );
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("one coordinate is one package"));
}

/// A declared checkout nothing imports claims nothing, so it does not stand in
/// the way of the checkout the build reaches.
#[test]
fn a_declared_checkout_nothing_imports_claims_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    two_checkouts(root);
    library(
        &root.join("app"),
        "\"lib:fork\" = { path = \"../fork\" }\n\"acme:dep\" = { path = \"../dep\" }\n",
        "use { v } from \"acme:dep\";\npub fn api() -> i32 { return v(); }\n",
    );
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .success();
}

/// A package reached by a path before another package declares it stays one
/// package: its files keep one identity however they are reached after.
#[test]
fn a_package_reached_by_a_path_then_declared_is_one_package() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let b = root.join("b");
    library(
        &b,
        "",
        "use { Token } from \"./x.wado\";\npub fn make() -> Token { return Token { v: 1 }; }\n",
    );
    fs::write(b.join("src/x.wado"), "pub struct Token { pub v: i32 }\n").unwrap();
    let a = root.join("a");
    library(
        &a,
        "\"lib:b\" = { path = \"../b\" }\n",
        "pub fn unused() {}\n",
    );
    fs::write(
        a.join("src/y.wado"),
        "use { make } from \"lib:b\";\nuse { Token } from \"../../b/src/x.wado\";\n\
         pub fn mint() -> Token { return make(); }\n",
    )
    .unwrap();
    library(
        &root.join("app"),
        "",
        "use { Token } from \"../../b/src/x.wado\";\nuse { mint } from \"../../a/src/y.wado\";\n\
         pub fn api() -> i32 { let t: Token = mint(); return t.v; }\n",
    );
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .success();
}

/// A file of such a package reached by its name is named by its package.
#[test]
fn an_exported_file_of_a_package_reached_by_a_path_is_named_by_its_package() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let b = root.join("b");
    exporting_library(
        &b,
        &["src/sub/x.wado"],
        "",
        "pub fn make() -> i32 { return 1; }\n",
    );
    fs::create_dir(b.join("src/sub")).unwrap();
    fs::write(
        b.join("src/sub/x.wado"),
        "pub fn x() -> i32 { return 2; }\n",
    )
    .unwrap();
    library(
        &root.join("a"),
        "\"lib:b\" = { path = \"../b\" }\n",
        "use { x } from \"lib:b/src/sub/x.wado\";\npub fn ax() -> i32 { return x(); }\n",
    );
    library(
        &root.join("app"),
        "",
        "use { make } from \"../../b/src/lib.wado\";\nuse { ax } from \"../../a/src/lib.wado\";\n\
         export fn run() { let _ = make() + ax(); }\n",
    );
    wado_in(&root.join("app"))
        .args(["dump", "--modules", "src/lib.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\n  acme:b@0.1.0/src/sub/x.wado\n",
        ));
}

/// A single-file dependency reached by its name and by a path is one module,
/// with one type.
#[test]
fn a_single_file_dependency_reached_by_a_path_is_one_module() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    library(
        &app,
        "\"lib:token\" = { path = \"src/token.wado\" }\n",
        "use { Token } from \"lib:token\";\nuse { make } from \"./token.wado\";\n\
         pub fn api() -> i32 { let t: Token = make(); return t.v; }\n",
    );
    fs::write(
        app.join("src/token.wado"),
        "pub struct Token { pub v: i32 }\npub fn make() -> Token { return Token { v: 1 }; }\n",
    )
    .unwrap();
    wado_in(&app)
        .args(["check", "src/lib.wado"])
        .assert()
        .success();
}

/// A package reached back as a dependency of a package it reaches by a path is
/// the entry's own package: its files keep one identity, so one type.
#[test]
fn the_entry_package_reached_back_as_a_dependency_is_one_package() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    library(&app, "", "pub use { Token } from \"./token.wado\";\n");
    fs::write(
        app.join("src/token.wado"),
        "pub struct Token { pub v: i32 }\n",
    )
    .unwrap();
    library(
        &app.join("side"),
        "\"lib:app\" = { path = \"..\" }\n",
        "use { Token } from \"lib:app\";\npub fn make() -> Token { return Token { v: 1 }; }\n",
    );
    fs::write(
        app.join("src/token_test.wado"),
        "use { Token } from \"./token.wado\";\nuse { make } from \"../side/src/lib.wado\";\n\
         test { let t: Token = make(); assert t.v == 1; }\n",
    )
    .unwrap();
    wado_in(&app)
        .args(["test", "src/token_test.wado"])
        .assert()
        .success();
}

/// A dependency is named by the path the OS reaches it by, so a source tree
/// linked in from elsewhere still reaches it, as one package however reached.
#[cfg(unix)]
#[test]
fn a_dependency_is_keyed_by_the_path_the_os_reaches() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("leaf"),
        "",
        "pub struct Token { pub v: i32 }\npub fn make() -> Token { return Token { v: 1 }; }\n",
    );
    let leaf = "\"lib:leaf\" = { path = \"../leaf\" }\n";
    let mid = root.join("mid");
    library(&mid, leaf, "pub fn m() {}\n");
    fs::write(
        mid.join("src/part.wado"),
        "use { Token } from \"lib:leaf\";\npub fn take(t: Token) -> i32 { return t.v; }\n",
    )
    .unwrap();
    let app = root.join("app");
    library(&app, leaf, "pub fn unused() {}\n");
    // `src` lives two levels deeper than it appears, so `..` from it climbs
    // differently on disk than in its spelling.
    let far = root.join("far/away/src");
    fs::create_dir_all(&far).unwrap();
    fs::write(
        far.join("lib.wado"),
        "use { make } from \"lib:leaf\";\nuse { take } from \"../../../mid/src/part.wado\";\n\
         pub fn api() -> i32 { return take(make()); }\n",
    )
    .unwrap();
    fs::remove_dir_all(app.join("src")).unwrap();
    std::os::unix::fs::symlink(&far, app.join("src")).unwrap();
    wado_in(&app)
        .args(["check", "src/lib.wado"])
        .assert()
        .success();
}

/// A file in no package, reached by a path, declares no dependencies, whatever
/// its importer declares.
#[test]
fn a_file_in_no_package_declares_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("leaf"),
        "",
        "pub fn leaf() -> i32 { return 1; }\n",
    );
    fs::create_dir_all(root.join("loose")).unwrap();
    fs::write(
        root.join("loose/part.wado"),
        "use { leaf } from \"lib:leaf\";\npub fn part() -> i32 { return leaf(); }\n",
    )
    .unwrap();
    library(
        &root.join("app"),
        "\"lib:leaf\" = { path = \"../leaf\" }\n",
        "use { part } from \"../../loose/part.wado\";\npub fn api() -> i32 { return part(); }\n",
    );
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "dependency 'lib:leaf' is not declared: no wado.toml governs this module",
        ));
}

/// A dependency's bare import resolves against its own `[dependencies]`, at
/// any depth, and never against its consumer's.
#[test]
fn a_dependency_resolves_its_imports_against_its_own_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    library(
        &root.join("leaf"),
        "",
        "pub fn leaf() -> i32 { return 1; }\n",
    );
    library(
        &root.join("mid"),
        "\"lib:leaf\" = { path = \"../leaf\" }\n",
        "use { leaf } from \"lib:leaf\";\npub fn mid() -> i32 { return leaf() + 1; }\n",
    );
    library(
        &root.join("app"),
        "\"lib:mid\" = { path = \"../mid\" }\n",
        "use { mid } from \"lib:mid\";\npub fn api() -> i32 { return mid(); }\n",
    );
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .success();

    library(
        &root.join("mid"),
        "",
        "use { leaf } from \"lib:leaf\";\npub fn mid() -> i32 { return leaf() + 1; }\n",
    );
    library(
        &root.join("app"),
        "\"lib:mid\" = { path = \"../mid\" }\n\"lib:leaf\" = { path = \"../leaf\" }\n",
        "use { mid } from \"lib:mid\";\npub fn api() -> i32 { return mid(); }\n",
    );
    wado_in(&root.join("app"))
        .args(["check", "src/lib.wado"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("dependency 'lib:leaf' is not declared in [dependencies] of ")
                .and(predicate::str::contains("mid/wado.toml")),
        );
}

/// With no manifest at all, the same import says there is none to declare it in.
#[test]
fn an_undeclared_alias_without_a_manifest_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("main.wado"),
        "use { x } from \"lib:nothere\";\n\nexport fn run() {\n    x();\n}\n",
    )
    .unwrap();

    wado_in(tmp.path())
        .args(["check", "main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "dependency 'lib:nothere' is not declared: no wado.toml governs this module, \
             and the `use` gives no inline source",
        ));
}

/// Two separate consumer projects may use the SAME dependency alias
/// (`greet`) for DIFFERENT packages. The dependency index is built per
/// project (per compile, on a fresh interner), so each resolves to its own
/// package with no cross-contamination.
#[test]
fn same_alias_different_package_resolves_per_project() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    for (pkg, msg) in [("greet_a", "from A"), ("greet_b", "from B")] {
        let dir = root.join(pkg);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("wado.toml"),
            format!("[package]\nnamespace = \"acme\"\nname = \"{pkg}\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n"),
        )
        .unwrap();
        fs::write(
            dir.join("src/lib.wado"),
            format!("export fn greeting() -> String {{ return \"{msg}\"; }}\n"),
        )
        .unwrap();
    }

    // Both apps alias the dependency as `greet`, pointing at different packages.
    for (app, dep, expected) in [
        ("app_a", "greet_a", "from A"),
        ("app_b", "greet_b", "from B"),
    ] {
        let dir = root.join(app);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("wado.toml"),
            format!(
                r#"[package]
namespace = "acme"
name = "{app}"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"

[dependencies]
greet = {{ path = "../{dep}" }}
"#
            ),
        )
        .unwrap();
        fs::write(
            dir.join("src/main.wado"),
            r#"use { println, Stdout } from "core:cli";
use { greeting } from "greet";

export fn run() with Stdout {
    println(greeting());
}
"#,
        )
        .unwrap();

        wado_in(&dir)
            .args(["run", "src/main.wado"])
            .assert()
            .success()
            .stdout(predicate::str::contains(expected));
    }
}

/// Two different aliases pointing at the SAME package resolve to one module
/// identity, so a type defined in that package unifies across both import
/// paths (no duplicate compilation / mismatched types).
#[test]
fn two_aliases_for_one_package_share_type_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let shared = root.join("shared");
    fs::create_dir_all(shared.join("src")).unwrap();
    fs::write(
        shared.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"shared\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    fs::write(
        shared.join("src/lib.wado"),
        r#"export struct Point {
    pub x: i32,
}

export fn origin() -> Point {
    return Point { x: 42 };
}

export fn get_x(p: Point) -> i32 {
    return p.x;
}
"#,
    )
    .unwrap();

    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        r#"[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"

[dependencies]
a = { path = "../shared" }
b = { path = "../shared" }
"#,
    )
    .unwrap();
    // `origin` comes via alias `a`, `get_x` via alias `b`; the `Point` value
    // flows from one to the other and must be the same type.
    fs::write(
        app.join("src/main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { origin } from "a";
use { get_x } from "b";

export fn run() with Stdout {
    let p = origin();
    println(`${get_x(p)}`);
}
"#,
    )
    .unwrap();

    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("42"));
}
