//! A package compiled as one program (`wado_compiler::compile_package`): the
//! modules its entries reach are production code, every other member is test
//! code. It reports the unused lints of every member, and anything else only
//! where no entry's own compile judges it.

use std::collections::BTreeMap;

use crate::common::{in_memory_host, runtime};
use wado_compiler::{Code, Diagnostic, Severity};
use wado_compiler::{CompilerOptions, Lints, OptLevel, PackageSources};
use wado_path_pattern::WadoPath;

/// The unused diagnostics of a package made of `files`, the first of which is
/// its one entry, as `(code, message)` pairs.
fn package_unused(files: &[(&str, &str)]) -> Vec<(Code, String)> {
    package_unused_in(files, Lints::default())
}

/// [`package_unused`], reported in the modules `lints` names.
fn package_unused_in(files: &[(&str, &str)], lints: Lints) -> Vec<(Code, String)> {
    compile_package(files, lints)
        .into_iter()
        .filter(|d| d.code.is_unused_lint())
        .map(|d| (d.code, d.message))
        .collect()
}

/// The world the tests' manifest gives its one entry, the first member.
const LIB_WORLD: &str = "test:pkg/pkg";

/// Everything the package compile of `files` reports.
fn compile_package(files: &[(&str, &str)], lints: Lints) -> Vec<Diagnostic> {
    compile_package_given(files, LIB_WORLD, lints)
}

/// [`compile_package`], its first member given `world`.
fn compile_package_given(files: &[(&str, &str)], world: &str, lints: Lints) -> Vec<Diagnostic> {
    let rooted: Vec<(String, &str)> = files
        .iter()
        .map(|(path, source)| (format!("./{path}"), *source))
        .collect();
    let rooted: Vec<(&str, &str)> = rooted.iter().map(|(p, s)| (p.as_str(), *s)).collect();
    let host = in_memory_host(&rooted);
    let package = PackageSources {
        root: WadoPath::parse(".").unwrap(),
        members: rooted.iter().map(|(path, _)| (*path).to_string()).collect(),
        given_worlds: BTreeMap::from([(rooted[0].0.to_string(), vec![world.to_string()])]),
    };
    let options = CompilerOptions {
        target_world: Some("test".to_string()),
        opt_level: OptLevel::O0,
        analysis_only: true,
        lints,
        ..Default::default()
    };
    // A failed compile reports why through `host`, which the caller reads.
    let _ = runtime().block_on(wado_compiler::compile_package(&host, package, options));
    host.diagnostics()
}

const LIB: &str = r#"
pub use { offered } from "./impl.wado";
use { helper } from "./impl.wado";

pub fn api() -> i32 { return helper(); }
"#;

const IMPL: &str = r#"
internal fn helper() -> i32 { return 1; }
internal fn unused_internal() -> i32 { return 2; }
internal fn tested_only() -> i32 { return 3; }
pub fn offered() -> i32 { return 4; }
pub fn unoffered() -> i32 { return 5; }
"#;

const IMPL_TEST: &str = r#"
use { tested_only, unoffered } from "./impl.wado";

fn check(n: i32) -> bool { return n > 0; }
fn stale_helper() -> i32 { return 6; }

test "impl" {
    assert check(tested_only());
    assert check(unoffered());
}
"#;

const SCRIPT: &str = r#"
use { Command } from "wasi:cli";

export(Command::run) fn run() { step(); }
fn step() { }
"#;

fn diagnostics() -> Vec<(Code, String)> {
    package_unused(&[
        ("lib.wado", LIB),
        ("impl.wado", IMPL),
        ("impl_test.wado", IMPL_TEST),
        ("scripts/script.wado", SCRIPT),
    ])
}

fn reported(diags: &[(Code, String)], code: Code, message: &str) -> bool {
    diags.iter().any(|(c, m)| *c == code && m == message)
}

#[test]
fn an_internal_item_another_member_uses_is_not_reported() {
    let diags = diagnostics();
    assert!(
        !diags.iter().any(|(_, m)| m.contains("`helper`")),
        "{diags:?}"
    );
}

#[test]
fn an_internal_item_no_member_uses_is_never_used() {
    let diags = diagnostics();
    assert!(
        reported(
            &diags,
            Code::DeadFunction,
            "function `unused_internal` is never used"
        ),
        "{diags:?}"
    );
}

#[test]
fn production_code_only_a_test_reaches_is_only_used_by_tests() {
    let diags = diagnostics();
    assert!(
        reported(
            &diags,
            Code::TestOnlyFunction,
            "function `tested_only` is only used by tests"
        ),
        "{diags:?}"
    );
}

#[test]
fn a_pub_item_no_entry_offers_is_not_a_root() {
    let diags = diagnostics();
    assert!(
        reported(
            &diags,
            Code::TestOnlyFunction,
            "function `unoffered` is only used by tests"
        ),
        "{diags:?}"
    );
}

#[test]
fn what_an_entry_offers_is_a_root() {
    let diags = diagnostics();
    assert!(
        !diags
            .iter()
            .any(|(_, m)| m.contains("`offered`") || m.contains("`api`")),
        "{diags:?}"
    );
}

#[test]
fn a_program_beside_the_entries_is_its_own_root() {
    let diags = diagnostics();
    assert!(
        !diags
            .iter()
            .any(|(_, m)| m.contains("`run`") || m.contains("`step`")),
        "{diags:?}"
    );
}

#[test]
fn a_test_helper_a_test_reaches_is_not_reported() {
    let diags = diagnostics();
    assert!(
        !diags.iter().any(|(_, m)| m.contains("`check`")),
        "{diags:?}"
    );
}

#[test]
fn a_generated_module_keeps_what_it_calls_used() {
    let diags = package_unused(&[
        (
            "lib.wado",
            r#"use { parse } from "./parser.wado"; pub fn api() -> i32 { return parse(); }"#,
        ),
        (
            "parser.wado",
            r#"#![generated(by = "test")]
use { shift } from "./runtime.wado";
pub fn parse() -> i32 { return shift(); }"#,
        ),
        ("runtime.wado", "internal fn shift() -> i32 { return 1; }"),
    ]);
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn a_generated_module_importing_only_the_stdlib_keeps_its_declarations() {
    let diags = package_unused(&[
        (
            "lib.wado",
            r#"use { parse } from "./parser.wado"; pub fn api() -> i32 { return parse(); }"#,
        ),
        (
            "parser.wado",
            r#"#![generated(by = "test")]
use { TreeMap } from "core:collections";
pub fn parse() -> i32 {
    let braces = `{${"}"}`;
    if braces.len() > 0 && '{' != '}' { return TreeMap::<i32, i32>::new().len(); }
    return 0;
}"#,
        ),
    ]);
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn a_generated_module_reports_only_when_its_lints_are_asked_for() {
    let files = [
        (
            "lib.wado",
            r#"use { parse } from "./parser.wado"; pub fn api() -> i32 { return parse(); }"#,
        ),
        (
            "parser.wado",
            r#"#![generated(by = "test")]
pub fn parse() -> i32 { return 1; }
fn unused_rule() -> i32 { return 2; }"#,
        ),
    ];
    let dead = |diags: &[(Code, String)]| {
        reported(
            diags,
            Code::DeadFunction,
            "function `unused_rule` is never used",
        )
    };
    assert!(!dead(&package_unused(&files)));
    assert!(dead(&package_unused_in(&files, Lints::Generated)));
}

#[test]
fn a_member_leaves_out_defaults_of_generated_and_stdlib_functions() {
    let diags = package_unused(&[
        (
            "lib.wado",
            r#"use { parse } from "./parser.wado";
use { to_string } from "core:json";
pub fn api() -> String { return `${parse()}${to_string(&1).unwrap()}`; }"#,
        ),
        (
            "parser.wado",
            r#"#![generated(by = "test")]
pub fn parse(n: i32 = 1) -> i32 { return n; }"#,
        ),
    ]);
    assert!(diags.is_empty(), "{diags:?}");
}

const SHADOWING: &str = r#"pub fn api() -> i32 { let api = 1; return api; }"#;

#[test]
fn a_production_module_reports_only_its_unused_lints() {
    let diags = compile_package(&[("lib.wado", SHADOWING)], Lints::default());
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn a_test_member_reports_its_warnings() {
    let diags = compile_package(
        &[
            ("lib.wado", "pub fn api() -> i32 { return 1; }"),
            ("api_test.wado", SHADOWING),
        ],
        Lints::default(),
    );
    assert!(
        diags.iter().any(|d| d.code == Code::ShadowedName),
        "{diags:?}"
    );
}

#[test]
fn a_test_member_reports_its_errors() {
    let diags = compile_package(
        &[
            ("lib.wado", "pub fn api() -> i32 { return 1; }"),
            ("bad_test.wado", r#"test { let n: i32 = "one"; }"#),
        ],
        Lints::default(),
    );
    assert!(
        diags.iter().any(|d| d.severity == Severity::Error
            && d.span
                .as_ref()
                .is_some_and(|s| s.file.ends_with("bad_test.wado"))),
        "{diags:?}"
    );
}

/// The member-world errors the package compile of `files` reports, its first
/// member given `world`, as `(file, message)` pairs.
fn member_world_errors(files: &[(&str, &str)], world: &str) -> Vec<(String, String)> {
    compile_package_given(files, world, Lints::default())
        .into_iter()
        .filter(|d| d.code == Code::MemberWorld)
        .map(|d| (d.span.map(|s| s.file).unwrap_or_default(), d.message))
        .collect()
}

#[test]
fn a_member_exporting_with_no_world_is_an_error() {
    let errors = member_world_errors(
        &[
            ("lib.wado", "pub fn api() -> i32 { return 1; }"),
            ("tools/tool.wado", "export fn run() { }"),
        ],
        LIB_WORLD,
    );
    assert!(
        matches!(&errors[..], [(file, _)] if file.ends_with("tools/tool.wado")),
        "{errors:?}"
    );
}

#[test]
fn a_member_naming_its_world_needs_no_other() {
    let errors = member_world_errors(
        &[
            ("lib.wado", LIB),
            ("impl.wado", IMPL),
            ("scripts/script.wado", SCRIPT),
        ],
        LIB_WORLD,
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn a_member_an_entry_reaches_needs_no_world() {
    let errors = member_world_errors(
        &[
            (
                "lib.wado",
                r#"use { part } from "./part.wado"; pub fn api() -> i32 { return part(); }"#,
            ),
            ("part.wado", "export fn part() -> i32 { return 1; }"),
        ],
        LIB_WORLD,
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn a_member_naming_a_world_it_was_not_given_is_an_error() {
    let errors = member_world_errors(&[("main.wado", SCRIPT)], "wasi:http/service");
    assert!(
        matches!(&errors[..], [(file, _)] if file.ends_with("main.wado")),
        "{errors:?}"
    );
}

#[test]
fn a_member_naming_a_world_it_was_given_is_no_error() {
    let errors = member_world_errors(&[("main.wado", SCRIPT)], "wasi:cli/command");
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn a_member_naming_its_world_is_held_to_its_signatures() {
    let errors: Vec<(String, String)> = compile_package(
        &[
            ("lib.wado", "pub fn api() -> i32 { return 1; }"),
            (
                "tools/tool.wado",
                r#"use { Command } from "wasi:cli"; export(Command::run) fn main(x: i32) { }"#,
            ),
        ],
        Lints::default(),
    )
    .into_iter()
    .filter(|d| d.code == Code::WorldConformance)
    .map(|d| (d.span.map(|s| s.file).unwrap_or_default(), d.message))
    .collect();
    assert!(
        matches!(&errors[..], [(file, message)]
            if file.ends_with("tools/tool.wado")
                && message.contains("has 1 parameter(s), but the world expects 0")),
        "{errors:?}"
    );
}

/// The errors the package compile of `files` reports in `file`, as messages.
fn errors_in(files: &[(&str, &str)], file: &str) -> Vec<String> {
    compile_package(files, Lints::default())
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .filter(|d| d.span.as_ref().is_some_and(|s| s.file.ends_with(file)))
        .map(|d| d.message)
        .collect()
}

#[test]
fn a_member_naming_its_world_is_held_to_it_where_an_entry_reaches_it() {
    let errors = errors_in(
        &[
            (
                "lib.wado",
                r#"use { shared } from "./tool.wado"; pub fn api() -> i32 { return shared(); }"#,
            ),
            (
                "tool.wado",
                r#"use { Command } from "wasi:cli";
export(Command::run) fn main(x: i32) { }
pub fn shared() -> i32 { return 1; }"#,
            ),
        ],
        "tool.wado",
    );
    assert!(
        matches!(&errors[..], [message] if message.contains("but the world expects 0")),
        "{errors:?}"
    );
}

#[test]
fn a_member_naming_its_world_puts_its_exports_on_the_boundary() {
    let errors = errors_in(
        &[
            ("lib.wado", "pub fn api() -> i32 { return 1; }"),
            (
                "tools/tool.wado",
                r#"use { Command } from "wasi:cli";
export(Command::run) fn main() { }
export fn half(x: f16) { }"#,
            ),
        ],
        "tools/tool.wado",
    );
    assert!(
        matches!(&errors[..], [message] if message.contains("export function `half`")),
        "{errors:?}"
    );
}

/// An entry and a member naming its world, both reaching a function that
/// brings in `core:fuel`.
const FUEL_SHARED: [(&str, &str); 3] = [
    (
        "main.wado",
        r#"use { bench } from "./util.wado"; export fn run() with FuelHost { bench(); }
use { FuelHost } from "core:fuel";"#,
    ),
    (
        "tool.wado",
        r#"use { Command } from "wasi:cli"; use { FuelHost } from "core:fuel";
use { bench } from "./util.wado";
export(Command::run) fn main() with FuelHost { bench(); }"#,
    ),
    (
        "util.wado",
        r#"use { measure, FuelHost } from "core:fuel";
pub fn bench() with FuelHost { let _ = measure("one", &mut || 1); }"#,
    ),
];

/// The world-import errors the package compile of [`FUEL_SHARED`] reports,
/// its entry given `world`.
fn fuel_shared_world_imports(world: &str) -> Vec<String> {
    compile_package_given(&FUEL_SHARED, world, Lints::default())
        .into_iter()
        .filter(|d| d.code == Code::WorldImport)
        .map(|d| d.message)
        .collect()
}

#[test]
fn a_world_import_an_entry_compile_judges_is_not_reported_again() {
    let errors = fuel_shared_world_imports("wasi:cli/command");
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn a_world_import_no_entry_compile_judges_is_reported() {
    let errors = fuel_shared_world_imports(LIB_WORLD);
    assert!(
        matches!(&errors[..], [message] if message.contains("`wasi:cli/command` world")),
        "{errors:?}"
    );
}

#[test]
fn a_test_helper_nothing_reaches_is_never_used() {
    let diags = diagnostics();
    assert!(
        reported(
            &diags,
            Code::DeadFunction,
            "function `stale_helper` is never used"
        ),
        "{diags:?}"
    );
}
