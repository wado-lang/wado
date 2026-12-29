//! Shared helpers for wado-cli integration tests.
//!
//! Each test file pulls these in via `mod common;`. The file also compiles
//! as its own (empty) integration test binary; `#![allow(dead_code)]`
//! quiets warnings when an individual test file uses only a subset.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use tempfile::TempDir;

/// Repository root (parent of `wado-cli/`).
pub fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn wado_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin!("wado").into()
}

/// The XDG homes every `wado` this binary runs is given. A `static` is never
/// dropped, so the directory sits under cargo's target tmpdir, which
/// `cargo clean` removes.
fn xdg_homes() -> &'static Path {
    static DIR: OnceLock<TempDir> = OnceLock::new();
    DIR.get_or_init(|| tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap())
        .path()
}

/// The user cache, so a file a test writes in no package caches there rather
/// than in the real one.
fn user_cache() -> PathBuf {
    xdg_homes().join("cache")
}

/// `XDG_CONFIG_HOME`: it holds no `wado/config.toml`, so the real user's
/// config never reaches a test.
fn user_config_home() -> PathBuf {
    xdg_homes().join("config")
}

/// The freshly built `wado`, run in `dir` and kept off the real user's cache
/// and config. A test that drives the child itself (a server, a pipe) takes
/// this rather than [`wado_in`].
pub fn wado_process(dir: &Path) -> Command {
    let mut cmd = Command::new(wado_bin());
    cmd.current_dir(dir)
        .env("XDG_CACHE_HOME", user_cache())
        .env("XDG_CONFIG_HOME", user_config_home());
    cmd
}

/// `wado` invocation rooted at the project root. Use this when the test
/// drives an example file (e.g. `example/hello.wado`) by relative path.
pub fn wado() -> assert_cmd::Command {
    wado_in(&project_root())
}

/// `wado test`, reading no cached result: a test of the runner's own output
/// needs every file compiled and run, however often it ran before.
pub fn wado_test() -> assert_cmd::Command {
    let mut cmd = wado();
    cmd.args(["test", "--no-cache"]);
    cmd
}

/// `wado` invocation rooted at `dir`. Use this when the test creates a
/// self-contained workspace (`wado.toml`, sources) under a tempdir.
pub fn wado_in(dir: &Path) -> assert_cmd::Command {
    wado_process(dir).into()
}

/// Runs `git` in `dir`, committing as nobody in particular.
pub fn git(dir: &Path, args: &[&str]) {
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

pub use wado_host::sync::current_thread_runtime;

/// A package `acme:{name}` at version 0.1.0 in `dir`, whose `wado.toml` goes
/// on with `rest` and whose `src/{file}` is `source`.
pub fn write_package(dir: &Path, name: &str, rest: &str, file: &str, source: &str) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("wado.toml"),
        format!("[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"0.1.0\"\n{rest}"),
    )
    .unwrap();
    std::fs::write(dir.join("src").join(file), source).unwrap();
}

/// A library package `acme:{name}` in `dir`, whose `src/lib.wado` is `lib`.
pub fn write_library(dir: &Path, name: &str, lib: &str) {
    write_package(dir, name, "lib = \"src/lib.wado\"\n", "lib.wado", lib);
}

/// A package `acme:app` in `dir`, whose `wado.toml` ends with `tables` and
/// whose `src/main.wado` is `main`.
pub fn write_app(dir: &Path, tables: &str, main: &str) {
    write_package(dir, "app", &format!("\n{tables}"), "main.wado", main);
}

/// A one-schema Kiln project under `root`: `generator` turns `src/schema.bin`
/// into a `hello()` that `src/main.wado` prints.
pub fn write_kiln_project(root: &Path, package: &str, generator: &str, schema: &[u8]) {
    write_package(
        root,
        package,
        "\n[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n",
        "main.wado",
        r#"use { println, Stdout } from "core:cli";
use { hello } from "./schema.bin"
    with { generator: { module: "./gen.wado" } };

export fn run() with Stdout {
    println(`${hello()}`);
}
"#,
    );
    std::fs::write(root.join("src/gen.wado"), generator).unwrap();
    std::fs::write(root.join("src/schema.bin"), schema).unwrap();
}

/// Caches `component` under `cache` as `ghcr.io/acme:{name}@{version}`,
/// pulled by the digest `integrity`, as `wado fetch` leaves it.
pub fn cache_registry_component(
    cache: &Path,
    name: &str,
    version: &str,
    component: &Path,
    integrity: &str,
) {
    let relative = wado_manifest::cache::registry_cache_relative(
        "oci://ghcr.io",
        &format!("acme:{name}"),
        None,
        version,
        integrity,
    )
    .unwrap();
    let path = cache.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::copy(component, path).unwrap();
}

/// Writes a `wado.lock` in `dir` pinning `ghcr.io/acme:{name}@{version}` at
/// the digest `integrity`, as `wado fetch` leaves it beside
/// [`cache_registry_component`]'s copy.
pub fn lock_registry_component(dir: &Path, name: &str, version: &str, integrity: &str) {
    std::fs::write(
        dir.join("wado.lock"),
        format!(
            "[[package]]\nid = \"registry+oci://ghcr.io/acme:{name}\"\n\
             version = \"{version}\"\nintegrity = \"{integrity}\"\ndeps = []\n"
        ),
    )
    .unwrap();
}

/// The custom sections `(name, payload)` of a compiled component at `wasm_path`.
pub fn custom_sections(wasm_path: &Path) -> Vec<(String, Vec<u8>)> {
    let bytes = std::fs::read(wasm_path).unwrap();
    let mut out = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
        if let Ok(wasmparser::Payload::CustomSection(reader)) = payload {
            out.push((reader.name().to_string(), reader.data().to_vec()));
        }
    }
    out
}

/// Build a generator package + a consumer that routes a schema through it
/// via an inline `with { generator }` clause. Returns the consumer dir.
/// `wado compile` must be run in it to materialize the Kiln artifacts.
pub fn kiln_consumer_fixture(root: &Path) -> PathBuf {
    let gen_pkg = root.join("gen");
    std::fs::create_dir_all(gen_pkg.join("src")).unwrap();
    std::fs::write(
        gen_pkg.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"gen\"\nversion = \"0.1.0\"\n\n[world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n",
    )
    .unwrap();
    std::fs::write(
        gen_pkg.join("src/generator.wado"),
        r#"use { Request, Response, OutputFile, Error } from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> {
    return Result::Ok(Response {
        files: [OutputFile {
            path: "greeting.wado",
            content: `${req.origin().header()}pub fn greeting() -> String { return "hi"; }`,
            is_entry: true,
        }],
    });
}
"#,
    )
    .unwrap();

    let app = root.join("app");
    std::fs::create_dir_all(app.join("src")).unwrap();
    std::fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n[build-dependencies]\n\"lib:gen\" = { path = \"../gen\" }\n",
    )
    .unwrap();
    std::fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    std::fs::write(
        app.join("src/main.wado"),
        "use { println, Stdout } from \"core:cli\";\nuse { greeting } from \"./schema.idl\" with {\n    generator: { module: \"lib:gen\" },\n};\n\nexport fn run() with Stdout {\n    println(greeting());\n}\n",
    )
    .unwrap();
    app
}
