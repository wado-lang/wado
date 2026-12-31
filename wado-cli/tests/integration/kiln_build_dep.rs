//! End-to-end test: a Kiln generator referenced by a `lib:` nickname
//! `[build-dependencies]` specifier (`module: "lib:gen"`) instead of a relative
//! path.
//!
//! The specifier resolves against `[build-dependencies]` and dispatches on the
//! entry's source: a path entry reads the dependency package's
//! `[world]."core:kiln/generator"` entry, compiles it, runs it, and the
//! generated module is imported by the consumer.

use predicates::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};

use crate::common::{wado_in, write_app, write_library, write_package};

#[test]
fn generator_resolved_by_build_dependency_nickname() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    // Generator package: declares the `core:kiln/generator` world entry.
    let gen_pkg = root.join("gen");
    fs::create_dir_all(gen_pkg.join("src")).unwrap();
    fs::write(
        gen_pkg.join("wado.toml"),
        r#"[package]
namespace = "acme"
name = "gen"
version = "0.1.0"

[world]
"core:kiln/generator" = "src/generator.wado"
"#,
    )
    .unwrap();
    fs::write(
        gen_pkg.join("src/generator.wado"),
        r#"use { Request, Response, OutputFile, Error } from "core:kiln";

export struct Options {
    pub verbose: bool,
}

export fn generate(req: Request<Options>) -> Result<Response, Error> {
    let _ = req.options.verbose;
    return Result::Ok(Response {
        files: [OutputFile {
            path: "greeting.wado",
            content: `${req.origin().header()}pub fn greeting() -> String { return "hi from generator"; }`,
            is_entry: true,
        }],
    });
}
"#,
    )
    .unwrap();

    // Consumer: references the generator by a `lib:` nickname build-dependency.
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

[build-dependencies]
"lib:gen" = { path = "../gen" }
"#,
    )
    .unwrap();
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    fs::write(
        app.join("src/main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { greeting } from "./schema.idl" with {
    generator: {
        module: "lib:gen",
        options: { verbose: false },
    },
};

export fn run() with Stdout {
    println(greeting());
}
"#,
    )
    .unwrap();

    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hi from generator"));

    // `wado check` resolves the build-dependency generator too.
    wado_in(&app)
        .args(["check", "src/main.wado"])
        .assert()
        .success();

    // Run from below the package, whose own directory holds no `wado.toml`:
    // the package is found above the working directory, and the recorded
    // paths stay package-relative, as they are from the package root.
    fs::remove_dir_all(app.join("build")).unwrap();
    wado_in(&app.join("src"))
        .args(["check", "main.wado"])
        .assert()
        .success();
    let kiln_dir = app.join("build/kiln");
    let metadata = fs::read_dir(&kiln_dir)
        .unwrap()
        .map(|e| e.unwrap().path().join("schema.idl.kiln.json"))
        .find(|p| p.is_file())
        .expect("the invocation's metadata is written under the package root");
    let metadata = fs::read_to_string(metadata).unwrap();
    assert!(
        metadata.contains("\"path\": \"./src/schema.idl\""),
        "primary is recorded package-relative:\n{metadata}"
    );
}

/// A coordinate key names the generator package its path holds; one naming
/// another package is refused before the generator runs.
#[test]
fn a_build_dependency_key_names_the_package_its_path_holds() {
    let tmp = tempfile::tempdir().unwrap();
    let gen_pkg = tmp.path().join("gen");
    fs::create_dir_all(gen_pkg.join("src")).unwrap();
    fs::write(
        gen_pkg.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"gen\"\nversion = \"0.1.0\"\n\n\
         [world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n",
    )
    .unwrap();
    fs::write(gen_pkg.join("src/generator.wado"), "").unwrap();
    let app = tmp.path().join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [build-dependencies]\n\"acme:other\" = { path = \"../gen\" }\n",
    )
    .unwrap();
    fs::write(app.join("schema.idl"), "anything\n").unwrap();
    fs::write(
        app.join("main.wado"),
        "use { greeting } from \"./schema.idl\" with { generator: { module: \"acme:other\" } };\n\
         export fn run() { let _ = greeting(); }\n",
    )
    .unwrap();

    wado_in(&app)
        .args(["check", "main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "`acme:other` names the package `acme:other`, but its source declares `acme:gen`",
        ));
}

/// A path `[build-dependencies]` generator whose package is a **workspace
/// member** (so its `[package]` fields inherit from `[workspace.package]`),
/// invoked with a **bare relative entry path** (`src/main.wado`) from the
/// consumer directory.
///
/// This is the shape of the real `gale-highlight-wado` package. A bare relative
/// entry makes manifest discovery return an empty/relative project root; the
/// generator package's `wado.toml` is then resolved through a relative
/// `../gen` path that cannot locate the workspace root, so member inheritance
/// fails, the generator is not rewritten to a `LocalPath`, and the pipeline
/// reports it as an unsupported (registry-only) spec — "generator execution is
/// not available in this host". The manifest root must be absolute so the
/// dependency package resolves like it does under an absolute entry path.
#[test]
fn generator_build_dependency_in_workspace_member_bare_relative_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    // Workspace: members inherit version + namespace.
    fs::write(
        root.join("wado-workspace.toml"),
        r#"[workspace]
members = ["gen", "app"]

[workspace.package]
version = "0.1.0"
namespace = "acme"
"#,
    )
    .unwrap();

    // Generator package (workspace member: no explicit version/namespace).
    let gen_pkg = root.join("gen");
    fs::create_dir_all(gen_pkg.join("src")).unwrap();
    fs::write(
        gen_pkg.join("wado.toml"),
        r#"[package]
name = "gen"

[world]
"core:kiln/generator" = "src/generator.wado"
"#,
    )
    .unwrap();
    fs::write(
        gen_pkg.join("src/generator.wado"),
        r#"use { Request, Response, OutputFile, Error } from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> {
    let origin = req.origin();
    let _ = move req.primary.content;
    return Result::Ok(Response {
        files: [OutputFile {
            path: "greeting.wado",
            content: `${origin.header()}pub fn greeting() -> String { return "hi from generator"; }`,
            is_entry: true,
        }],
    });
}
"#,
    )
    .unwrap();

    // Consumer package (workspace member) referencing the generator by nickname.
    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        r#"[package]
name = "app"

[world]
"wasi:cli/command" = "src/main.wado"

[build-dependencies]
"lib:gen" = { path = "../gen", package = "acme:gen", version = "^0.1.0" }
"#,
    )
    .unwrap();
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    fs::write(
        app.join("src/main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { greeting } from "./schema.idl" with {
    generator: { module: "lib:gen" },
};

export fn run() with Stdout {
    println(greeting());
}
"#,
    )
    .unwrap();

    // Bare relative entry path from the consumer directory.
    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hi from generator"));
}

/// A clause in a source dependency's module resolves its generator through that
/// dependency's own `[build-dependencies]`, which the consumer does not declare,
/// and writes into the consumer's tree rather than the dependency's.
#[test]
fn a_dependency_clause_resolves_through_the_dependency_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let gen_pkg = root.join("gen");
    fs::create_dir_all(gen_pkg.join("src")).unwrap();
    fs::write(
        gen_pkg.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"gen\"\nversion = \"0.1.0\"\n\n\
         [world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n",
    )
    .unwrap();
    fs::write(
        gen_pkg.join("src/generator.wado"),
        r#"use { Request, Response, OutputFile, Error } from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> {
    return Result::Ok(Response {
        files: [OutputFile {
            path: "greeting.wado",
            content: `${req.origin().header()}use { leaf } from "lib:leaf";\npub fn greeting() -> String { return leaf(); }`,
            is_entry: true,
        }],
    });
}
"#,
    )
    .unwrap();

    // The generated module imports what the dependency declares, not the consumer.
    let leaf = root.join("leaf");
    fs::create_dir_all(leaf.join("src")).unwrap();
    fs::write(
        leaf.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"leaf\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    fs::write(
        leaf.join("src/lib.wado"),
        "pub fn leaf() -> String { return \"hi from a dependency\"; }\n",
    )
    .unwrap();

    let lib = root.join("lib");
    fs::create_dir_all(lib.join("src")).unwrap();
    fs::write(
        lib.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"lib\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n\n\
         [dependencies]\n\"lib:leaf\" = { path = \"../leaf\" }\n\n\
         [build-dependencies]\n\"lib:gen\" = { path = \"../gen\" }\n",
    )
    .unwrap();
    fs::write(lib.join("src/schema.idl"), "anything\n").unwrap();
    fs::write(
        lib.join("src/lib.wado"),
        r#"use { greeting } from "./schema.idl" with { generator: { module: "lib:gen" } };

pub fn hello() -> String {
    return greeting();
}
"#,
    )
    .unwrap();

    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [dependencies]\n\"lib:lib\" = { path = \"../lib\" }\n",
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { hello } from "lib:lib";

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
        .stdout(predicate::str::contains("hi from a dependency"));
    assert!(
        app.join("build/kiln").is_dir(),
        "the consumer's tree holds the output"
    );
    assert!(
        !lib.join("build").exists(),
        "the dependency's tree is not written"
    );

    // Reached by a path from a file in no package, the package still resolves its
    // clause through its own manifest.
    fs::write(
        tmp.path().join("main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { hello } from "./lib/src/lib.wado";

export fn run() with Stdout {
    println(hello());
}
"#,
    )
    .unwrap();
    wado_in(tmp.path())
        .args(["run", "main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hi from a dependency"));
    assert!(
        !lib.join("build").exists(),
        "the package's tree is not written"
    );
}

/// A dependency's clause names its files and its generator from the
/// dependency's own root, so what the generator sees, and the header it
/// writes, do not depend on which package depends on it.
#[test]
fn a_dependency_clause_names_its_files_from_its_own_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let lib = root.join("lib");
    fs::create_dir_all(lib.join("src")).unwrap();
    fs::write(
        lib.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"lib\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
    )
    .unwrap();
    let generator = |package: &Path, tag: &str| {
        fs::write(package.join("src/schema.idl"), "anything\n").unwrap();
        fs::write(
            package.join("src/gen.wado"),
            format!(
                r#"use {{ Request, Response, OutputFile, Error }} from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> {{
    return Result::Ok(Response {{
        files: [OutputFile {{
            path: "seen.wado",
            content: `${{req.origin().header()}}pub fn seen() -> String {{ return "{tag}:${{req.module}}|${{req.primary.path}}"; }}`,
            is_entry: true,
        }}],
    }});
}}
"#
            ),
        )
        .unwrap();
    };
    generator(&lib, "lib");
    fs::write(
        lib.join("src/lib.wado"),
        r#"use { seen } from "./schema.idl" with { generator: { module: "./gen.wado" } };

pub fn hello() -> String {
    return seen();
}
"#,
    )
    .unwrap();

    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [dependencies]\n\"lib:lib\" = { path = \"../lib\" }\n",
    )
    .unwrap();
    // The app names its own schema and generator alike: two files, two requests.
    generator(&app, "app");
    fs::write(
        app.join("src/main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { hello } from "lib:lib";
use { seen } from "./schema.idl" with { generator: { module: "./gen.wado" } };

export fn run() with Stdout {
    println(`${seen()} ${hello()}`);
}
"#,
    )
    .unwrap();

    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "app:./src/gen.wado|./src/schema.idl lib:./src/gen.wado|./src/schema.idl",
        ));
    let header = fs::read_dir(app.join("build/kiln"))
        .unwrap()
        .map(|e| e.unwrap().path().join("seen.wado"))
        .find(|p| p.is_file())
        .map(|p| fs::read_to_string(p).unwrap())
        .expect("the consumer's tree holds the output");
    assert!(
        header.starts_with(
            "#![generated(by = \"./src/gen.wado\", sources = [\"./src/schema.idl\"])]\n"
        ),
        "the header names the dependency's files from its root:\n{header}"
    );
}

/// A dependency's registry generator is declared by a requirement, which the
/// build resolves against the registry rather than refusing as an inline
/// version: here the registry is unreachable, so the listing is what fails.
#[test]
fn a_dependency_generator_requirement_is_resolved() {
    let tmp = tempfile::tempdir().unwrap();
    let app = registry_generator_consumer(tmp.path());
    wado_in(&app)
        .args(["compile", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("listing versions of `acme:gen`"))
        .stderr(predicate::str::contains("exact").not());
}

/// The consumer's lock pins a dependency's registry generator, as it pins the
/// consumer's own: the build takes the pinned version by its digest, and lists
/// no versions. Here the cache holds no component of the digest, so pulling it
/// is what fails.
#[test]
fn the_consumer_lock_pins_a_dependency_registry_generator() {
    let tmp = tempfile::tempdir().unwrap();
    let app = registry_generator_consumer(tmp.path());
    pins_the_dependency_generator(tmp.path(), &app);
}

/// A lock pins a generator a `use` names inline as it pins a declared one: the
/// build takes the pin, which stays recorded, and asks the registry nothing.
#[test]
fn the_lock_pins_an_inline_registry_generator() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    write_app(
        &app,
        "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n",
        "use { greeting } from \"./schema.idl\" with { generator: { module: \"acme:gen\", \
         version: \"1.2.0\", registry: \"oci://127.0.0.1:1\" } };\n\
         export fn run() { let _ = greeting(); }\n",
    );
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    pins_the_dependency_generator(tmp.path(), &app);
    let lock = fs::read_to_string(app.join("wado.lock")).unwrap();
    assert!(
        lock.contains("registry+oci://127.0.0.1:1/acme:gen"),
        "the pin stays recorded:\n{lock}"
    );
}

/// A dependency's clause runs the generator its own manifest names, whatever
/// the consumer declares under the same key.
#[test]
fn a_dependency_clause_runs_its_own_generator_beside_a_consumer_entry_of_its_key() {
    for consumer_tables in [
        "[build-dependencies]\n\"acme:gen\" = { git = \"file:///nowhere\", ref = \"main\" }\n",
        "[registries]\ndefault = \"oci://127.0.0.1:2\"\n\n\
         [build-dependencies]\n\"acme:gen\" = { version = \"^9.0.0\" }\n",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let app =
            registry_generator_consumer_declaring(tmp.path(), &format!("\n{consumer_tables}"));
        pins_the_dependency_generator(tmp.path(), &app);
    }
}

/// Pin the dependency's `acme:gen` at 1.2.0 in `app`'s lock, and check the
/// build takes that pin: the cache holds no component of its digest, so
/// pulling it is what fails.
fn pins_the_dependency_generator(root: &Path, app: &Path) {
    fs::write(
        app.join("wado.lock"),
        "[[build-dependency]]\nid = \"registry+oci://127.0.0.1:1/acme:gen\"\n\
         version = \"1.2.0\"\nintegrity = \"sha256:00\"\n\
         world = { \"core:kiln/generator\" = \"\" }\ndeps = []\n",
    )
    .unwrap();
    wado_in(app)
        .env("WADO_ROOT", root.join("wado-cache"))
        .args(["compile", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("generator `acme:gen@1.2.0`"))
        .stderr(predicate::str::contains("listing versions").not())
        .stderr(predicate::str::contains("panicked").not());
}

/// An app under `root` taking a library whose clause runs `acme:gen`, a
/// generator it requires at `^1.0.0` from a registry nothing can reach.
/// Answers the app's directory.
fn registry_generator_consumer(root: &Path) -> std::path::PathBuf {
    registry_generator_consumer_declaring(root, "")
}

/// [`registry_generator_consumer`], whose manifest ends with `tables`.
fn registry_generator_consumer_declaring(root: &Path, tables: &str) -> std::path::PathBuf {
    clause_consumer(
        root,
        "[build-dependencies]\n\"acme:gen\" = { version = \"^1.0.0\" }\n",
        "module: \"acme:gen\"",
        tables,
    )
}

/// An app under `root` taking a library whose clause names its generator by
/// `generator`, the fields of its `generator: { … }`, under the library's
/// `lib_tables` and a default registry nothing can reach. The app's manifest
/// ends with `app_tables`. Answers the app's directory.
fn clause_consumer(
    root: &Path,
    lib_tables: &str,
    generator: &str,
    app_tables: &str,
) -> std::path::PathBuf {
    let lib = root.join("lib");
    write_package(
        &lib,
        "lib",
        &format!(
            "lib = \"src/lib.wado\"\n\n\
             [registries]\ndefault = \"oci://127.0.0.1:1\"\n\n{lib_tables}"
        ),
        "lib.wado",
        &format!(
            "use {{ greeting }} from \"./schema.idl\" with {{ generator: {{ {generator} }} }};\n\
             pub fn hello() -> String {{ return greeting(); }}\n"
        ),
    );
    fs::write(lib.join("src/schema.idl"), "anything\n").unwrap();
    let app = root.join("app");
    write_app(
        &app,
        &format!(
            "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
             [dependencies]\n\"lib:lib\" = {{ path = \"../lib\" }}\n{app_tables}"
        ),
        "use { hello } from \"lib:lib\";\nexport fn run() { let _ = hello(); }\n",
    );
    app
}

/// A dependency's clause naming its generator inline is pinned by the
/// consumer's lock as the consumer's own is, its registry the dependency's
/// where the clause names none.
#[test]
fn the_lock_pins_a_dependency_inline_registry_generator() {
    for generator in [
        "module: \"acme:gen\", version: \"1.2.0\", registry: \"oci://127.0.0.1:1\"",
        "module: \"acme:gen\", version: \"1.2.0\"",
        "module: \"acme:gen@1.2.0\"",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let app = clause_consumer(tmp.path(), "", generator, "");
        pins_the_dependency_generator(tmp.path(), &app);
    }
}

/// A clause naming `@version` of a declared generator requires that version,
/// as its manifest requires its range, so the lock's pin of another is not
/// what runs.
#[test]
fn a_clause_version_is_a_requirement_of_the_generator() {
    let tmp = tempfile::tempdir().unwrap();
    let app = clause_consumer(
        tmp.path(),
        "[build-dependencies]\n\"acme:gen\" = { version = \"^1.0.0\" }\n",
        "module: \"acme:gen@1.3.0\"",
        "",
    );
    fs::write(
        app.join("wado.lock"),
        "[[build-dependency]]\nid = \"registry+oci://127.0.0.1:1/acme:gen\"\n\
         version = \"1.2.0\"\nintegrity = \"sha256:00\"\n\
         world = { \"core:kiln/generator\" = \"\" }\ndeps = []\n",
    )
    .unwrap();
    wado_in(&app)
        .env("WADO_ROOT", tmp.path().join("wado-cache"))
        .args(["compile", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("listing versions of `acme:gen`"))
        .stderr(predicate::str::contains("acme:gen@1.2.0").not());
}

/// A clause naming a generator its manifest declares names nothing inline,
/// whatever source the manifest gives.
#[test]
fn a_declared_generator_takes_no_inline_version() {
    for source in [
        "{ version = \"^1.0.0\" }",
        "{ git = \"file:///nowhere\", ref = \"main\" }",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        write_app(
            &app,
            &format!(
                "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
                 [registries]\ndefault = \"oci://127.0.0.1:1\"\n\n\
                 [build-dependencies]\n\"acme:gen\" = {source}\n"
            ),
            "use { greeting } from \"./schema.idl\" with { generator: { module: \"acme:gen\", \
             version: \"9.0.0\" } };\n\
             export fn run() { let _ = greeting(); }\n",
        );
        fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
        wado_in(&app)
            .env("WADO_ROOT", tmp.path().join("wado-cache"))
            .args(["compile", "src/main.wado"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "manifest and inline are exclusive",
            ));
    }
}

#[test]
fn a_declared_generator_takes_only_an_exact_version() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    write_app(
        &app,
        "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [registries]\ndefault = \"oci://127.0.0.1:1\"\n\n\
         [build-dependencies]\n\"acme:gen\" = { version = \"^1.0.0\" }\n",
        "use { greeting } from \"./schema.idl\" with { generator: { module: \"acme:gen@1.3\" } };\n\
         export fn run() { let _ = greeting(); }\n",
    );
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    wado_in(&app)
        .env("WADO_ROOT", tmp.path().join("wado-cache"))
        .args(["compile", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "\"acme:gen\": version \"1.3\" must be exact",
        ));
}

/// A generator package at `dir` whose one output says `greeting`.
pub(crate) fn greeting_generator(dir: &Path, greeting: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    let name = dir.file_name().unwrap().to_str().unwrap();
    fs::write(
        dir.join("wado.toml"),
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"0.1.0\"\n\n\
             [world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n"
        ),
    )
    .unwrap();
    fs::write(
        dir.join("src/generator.wado"),
        format!(
            r#"use {{ Request, Response, OutputFile, Error }} from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> {{
    return Result::Ok(Response {{
        files: [OutputFile {{
            path: "greeting.wado",
            content: `${{req.origin().header()}}pub fn greeting() -> String {{ return "{greeting}"; }}`,
            is_entry: true,
        }}],
    }});
}}
"#
        ),
    )
    .unwrap();
}

/// `wado update` compiles each entry from its own walk, so a module another
/// entry reached first still reaches its generated import.
#[test]
fn an_update_compiles_each_entry_from_its_own_walk() {
    let tmp = tempfile::tempdir().unwrap();
    greeting_generator(&tmp.path().join("gen"), "generated");
    let app = tmp.path().join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [build-dependencies]\n\"lib:gen\" = { path = \"../gen\" }\n",
    )
    .unwrap();
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    fs::write(
        app.join("src/greet.wado"),
        "use { greeting } from \"./schema.idl\" with { generator: { module: \"lib:gen\" } };\n\
         pub fn hello() -> String { return greeting(); }\n",
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        "use { hello } from \"./greet.wado\";\nexport fn run() { let _ = hello(); }\n",
    )
    .unwrap();
    fs::write(
        app.join("src/greet_test.wado"),
        "use { hello } from \"./greet.wado\";\ntest { assert hello() == \"generated\"; }\n",
    )
    .unwrap();
    wado_in(&app)
        .env("WADO_ROOT", tmp.path().join("wado-cache"))
        .arg("update")
        .assert()
        .success();
}

/// A clause names a file a dependency exports as its primary and as an input.
/// The generator, the header and the cache record see the file by its package
/// coordinate, never by where it sits on this machine, and an unlisted file is
/// refused at the package.
#[test]
fn a_clause_generates_from_files_a_dependency_exports() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let gen_pkg = root.join("gen");
    fs::create_dir_all(gen_pkg.join("src")).unwrap();
    fs::write(
        gen_pkg.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"gen\"\nversion = \"0.1.0\"\n\n\
         [world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n",
    )
    .unwrap();
    fs::write(
        gen_pkg.join("src/generator.wado"),
        r#"use { Request, Response, OutputFile, Error, read_text } from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> with Stream {
    let origin = req.origin();
    let mut text = read_text(move req.primary.content).unwrap();
    for let input of move req.inputs {
        text.push_str(&read_text(move input.content).unwrap());
    }
    return Result::Ok(Response {
        files: [OutputFile { path: "out.wado", content: `${origin.header()}${text}`, is_entry: true }],
    });
}
"#,
    )
    .unwrap();

    let schemas = root.join("schemas");
    fs::create_dir_all(schemas.join("assets")).unwrap();
    fs::write(
        schemas.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"schemas\"\nversion = \"0.2.0\"\n\
         lib = \"lib.wado\"\nexports = [\"assets/a.idl\", \"assets/b.idl\"]\n",
    )
    .unwrap();
    fs::write(schemas.join("lib.wado"), "").unwrap();
    fs::write(
        schemas.join("assets/a.idl"),
        "pub fn a() -> i32 { return 1; }\n",
    )
    .unwrap();
    fs::write(
        schemas.join("assets/b.idl"),
        "pub fn b() -> i32 { return 2; }\n",
    )
    .unwrap();
    fs::write(schemas.join("assets/hidden.idl"), "\n").unwrap();
    // A package nested where the files lie does not rename them.
    fs::write(
        schemas.join("assets/wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"nested\"\nversion = \"9.9.9\"\n\
         lib = \"nested.wado\"\n",
    )
    .unwrap();
    fs::write(schemas.join("assets/nested.wado"), "").unwrap();

    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [dependencies]\n\"lib:schemas\" = { path = \"../schemas\" }\n\n\
         [build-dependencies]\n\"lib:gen\" = { path = \"../gen\" }\n",
    )
    .unwrap();
    let main = |primary: &str| {
        fs::write(
            app.join("src/main.wado"),
            format!(
                r#"use {{ println, Stdout }} from "core:cli";
use {{ a, b }} from "lib:schemas/{primary}" with {{
    generator: {{ module: "lib:gen", inputs: ["lib:schemas/assets/b.idl"] }},
}};

export fn run() with Stdout {{
    println(`${{a() + b()}}`);
}}
"#
            ),
        )
        .unwrap();
        wado_in(&app).args(["run", "src/main.wado"]).assert()
    };

    main("assets/a.idl").success().stdout("3\n");
    let [generated, record] = ["out.wado", "a.idl.kiln.json"].map(|file| {
        let found = fs::read_dir(app.join("build/kiln"))
            .unwrap()
            .map(|entry| entry.unwrap().path().join(file))
            .find(|path| path.exists())
            .unwrap_or_else(|| panic!("no {file} under build/kiln"));
        fs::read_to_string(found).unwrap()
    });
    assert!(
        generated.starts_with(
            "#![generated(by = \"lib:gen\", sources = \
             [\"acme:schemas@0.2.0/assets/a.idl\", \"acme:schemas@0.2.0/assets/b.idl\"])]\n"
        ),
        "{generated}"
    );
    assert!(
        record.contains("\"acme:schemas@0.2.0/assets/a.idl\"")
            && !record.contains(root.to_str().unwrap()),
        "{record}"
    );
    assert!(
        !schemas.join("build").exists(),
        "the dependency's tree is not written"
    );

    // Moved elsewhere, the tree still hits the cache: nothing it records names
    // where a dependency lies.
    let generated_at = |app: &Path| {
        fs::read_dir(app.join("build/kiln"))
            .unwrap()
            .map(|entry| entry.unwrap().path().join("out.wado"))
            .find(|path| path.exists())
            .unwrap()
    };
    let written = fs::metadata(generated_at(&app))
        .unwrap()
        .modified()
        .unwrap();
    let moved = tmp.path().join("moved");
    fs::create_dir(&moved).unwrap();
    for package in ["gen", "schemas", "app"] {
        fs::rename(root.join(package), moved.join(package)).unwrap();
    }
    wado_in(&moved.join("app"))
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout("3\n");
    let rewritten = generated_at(&moved.join("app"));
    assert_eq!(
        fs::metadata(rewritten).unwrap().modified().unwrap(),
        written,
        "a warm cache leaves the output as it was"
    );
    for package in ["gen", "schemas", "app"] {
        fs::rename(moved.join(package), root.join(package)).unwrap();
    }

    // Run from outside the package, the exported file is still found.
    fs::write(
        schemas.join("assets/b.idl"),
        "pub fn b() -> i32 { return 3; }\n",
    )
    .unwrap();
    wado_in(root)
        .args(["run", "app/src/main.wado"])
        .assert()
        .success()
        .stdout("4\n");

    main("assets/hidden.idl")
        .failure()
        .stderr(predicate::str::contains(
            "package `lib:schemas` exports no file `assets/hidden.idl`",
        ));
}

/// The package `app` under `root`, which may generate a module of
/// [`greeting_generator`] from its `schema.idl`.
fn app_on_greeting_generator(root: &Path) -> PathBuf {
    greeting_generator(&root.join("gen"), "generated");
    let app = root.join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [build-dependencies]\n\"lib:gen\" = { path = \"../gen\" }\n",
    )
    .unwrap();
    fs::write(app.join("schema.idl"), "anything\n").unwrap();
    app
}

/// A `--compiler-*` option reaches a generator's compile, cached or not, and
/// what a skipped pass builds is not taken for what a run without it builds.
#[test]
fn a_compiler_option_reaches_the_generators_compile() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_on_greeting_generator(tmp.path());
    fs::write(
        app.join("greet.wado"),
        "use { greeting } from \"./schema.idl\" with { generator: { module: \"lib:gen\" } };\n\
         pub fn hello() -> String { return greeting(); }\n",
    )
    .unwrap();
    let check = |options: &[&str]| {
        wado_in(&app)
            .arg("check")
            .args(options)
            .arg("greet.wado")
            .assert()
            .success()
    };
    check(&[]);
    let index = || fs::read(app.join("build/kiln/generators.json")).unwrap();
    let recorded = index();
    // `check` compiles the module itself at `-O0`, which inlines nothing, so
    // only the generator's compile runs this pass.
    let traced = check(&[
        "--compiler-dump-after-optimizer-pass",
        "nir/inline",
        "--compiler-skip-optimizer-pass",
        "nir/licm",
    ]);
    traced.stderr(predicate::str::contains("=== NIR after nir/inline ==="));
    assert_eq!(recorded, index());
    check(&["--log-level", "debug"]).stderr(predicate::str::contains("kiln/run"));
    // A trace names its compile, or this one's would pass for the module's.
    check(&["--compiler-trace", "*"]).stderr(predicate::str::contains("] generator.wado: "));
}

/// An option that only prints leaves what a generator wrote as it was: the
/// record beside the outputs, and an edit made to one by hand.
#[test]
fn a_printing_compiler_option_leaves_the_generated_files() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_on_greeting_generator(tmp.path());
    fs::write(
        app.join("main.wado"),
        "use { println, Stdout } from \"core:cli\";\n\
         use { greeting } from \"./schema.idl\" with { generator: { module: \"lib:gen\", output_dir: \"./out\" } };\n\
         export fn run() with Stdout { println(greeting()); }\n",
    )
    .unwrap();
    let run = |options: &[&str]| {
        wado_in(&app)
            .arg("run")
            .args(options)
            .arg("main.wado")
            .assert()
            .success()
    };
    run(&[]).stdout("generated\n");
    let output = app.join("out/greeting.wado");
    let edited = fs::read_to_string(&output)
        .unwrap()
        .replace("generated\"", "edited\"");
    fs::write(&output, edited).unwrap();
    let record = || {
        fs::read_dir(app.join("out"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().ends_with(".kiln.json"))
            .map(|path| fs::read(path).unwrap())
            .expect("the record is beside the outputs")
    };
    let recorded = record();
    run(&["--compiler-dump-after-optimizer-pass", "nir/inline"])
        .stdout("edited\n")
        .stderr(predicate::str::contains("=== NIR after nir/inline ==="));
    assert_eq!(recorded, record());
}

/// A clause in a file no `wado.toml` governs has no `[build-dependencies]` to
/// name its generator through, whatever its importer declares.
#[test]
fn a_clause_in_no_package_names_no_build_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    greeting_generator(&root.join("gen"), "hi");
    fs::create_dir_all(root.join("loose")).unwrap();
    fs::write(root.join("loose/schema.idl"), "anything\n").unwrap();
    fs::write(
        root.join("loose/part.wado"),
        r#"use { greeting } from "./schema.idl" with { generator: { module: "lib:gen" } };

pub fn part() -> String {
    return greeting();
}
"#,
    )
    .unwrap();
    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
         [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [dependencies]\n\"lib:part\" = { path = \"../loose/part.wado\" }\n\n\
         [build-dependencies]\n\"lib:gen\" = { path = \"../gen\" }\n",
    )
    .unwrap();
    fs::write(
        app.join("src/main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { part } from "lib:part";

export fn run() with Stdout {
    println(part());
}
"#,
    )
    .unwrap();
    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "kiln: generator `lib:gen` is not in the [build-dependencies] of \
             `../loose/part.wado`, which no wado.toml governs",
        ));
}

/// One schema two packages generate from: each clause resolves its generator
/// through its own package and names the schema its own way, so each generates
/// its own output, whichever generator the other resolves.
#[test]
fn two_packages_clauses_on_one_schema_each_generate_their_own() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    greeting_generator(&root.join("gen_a"), "from a");
    greeting_generator(&root.join("gen_b"), "from b");

    let lib = root.join("lib");
    fs::create_dir_all(lib.join("src")).unwrap();
    fs::write(
        lib.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"lib\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n\
         exports = [\"src/schema.idl\"]\n\n\
         [build-dependencies]\n\"lib:gen\" = { path = \"../gen_b\" }\n",
    )
    .unwrap();
    fs::write(lib.join("src/schema.idl"), "anything\n").unwrap();
    fs::write(
        lib.join("src/lib.wado"),
        r#"use { greeting } from "./schema.idl" with { generator: { module: "lib:gen" } };

pub fn hello() -> String {
    return greeting();
}
"#,
    )
    .unwrap();

    let app = root.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    let app_manifest = |generator: &str| {
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
             [dependencies]\n\"lib:lib\" = {{ path = \"../lib\" }}\n\n\
             [build-dependencies]\n\"lib:gen\" = {{ path = \"../{generator}\" }}\n"
        )
    };
    fs::write(app.join("wado.toml"), app_manifest("gen_a")).unwrap();
    fs::write(
        app.join("src/main.wado"),
        r#"use { println, Stdout } from "core:cli";
use { greeting } from "lib:lib/src/schema.idl" with { generator: { module: "lib:gen" } };
use { hello } from "lib:lib";

export fn run() with Stdout {
    println(`${greeting()} ${hello()}`);
}
"#,
    )
    .unwrap();

    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("from a from b"));

    fs::write(app.join("wado.toml"), app_manifest("gen_b")).unwrap();
    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("from b from b"));
}

/// A generator whose two imports trade the packages they name reads the same
/// files as before, and is another generator: what it generated before is not
/// what it generates now.
#[test]
fn a_generator_whose_imports_trade_packages_generates_anew() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for name in ["a", "b"] {
        write_library(
            &root.join(name),
            name,
            &format!("pub fn word() -> String {{ return \"from {name}\"; }}\n"),
        );
    }
    let gen_pkg = root.join("gen");
    let bound = |chosen: &str, other: &str| {
        write_package(
            &gen_pkg,
            "gen",
            &format!(
                "\n[world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n\n\
                 [dependencies]\n\"lib:chosen\" = {{ path = \"../{chosen}\" }}\n\
                 \"lib:other\" = {{ path = \"../{other}\" }}\n"
            ),
            "generator.wado",
            r#"use { Request, Response, OutputFile, Error } from "core:kiln";
use { word } from "lib:chosen";
use { word as unused } from "lib:other";

export fn generate(req: Request) -> Result<Response, Error> {
    let _ = unused();
    return Result::Ok(Response {
        files: [OutputFile {
            path: "greeting.wado",
            content: `${req.origin().header()}pub fn greeting() -> String { return "${word()}"; }`,
            is_entry: true,
        }],
    });
}
"#,
        );
    };
    bound("a", "b");
    let app = root.join("app");
    write_app(
        &app,
        "[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n\
         [build-dependencies]\n\"lib:gen\" = { path = \"../gen\" }\n",
        r#"use { println, Stdout } from "core:cli";
use { greeting } from "./schema.idl" with { generator: { module: "lib:gen" } };

export fn run() with Stdout {
    println(greeting());
}
"#,
    );
    fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("from a"));

    bound("b", "a");
    wado_in(&app)
        .args(["run", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("from b"));
}
