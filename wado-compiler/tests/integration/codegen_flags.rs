//! Tests for the `-f <flag>` codegen feature flags plumbed through
//! [`CompilerOptions::codegen_flags`].
//!
//! Covers `branch-hinting`, `bare-asserts` and `wide-arithmetic`; the
//! `contract-checks` and `cold-paths` fixtures state theirs. Each test
//! asserts on the disassembled WAT (or the run output) so it pins the actual
//! codegen difference rather than an internal detail.

use std::path::Path;

use crate::common::{compile_source_with_compiler_options, run_wasm};
use wado_compiler::{CompilerOptions, OptLevel};
use wasmparser::{Parser, Payload};

/// Sources covering every branch-hint producer: an explicit `cold_path()`
/// marker, a synthesized one (`assert`), and a trap branch that the WIR-level
/// inference would hint on its own. `-f no-branch-hinting` must silence all
/// of them.
const BRANCH_HINT_SOURCE: &str = r#"
#[inline(never)]
fn guarded(x: i32) -> i32 {
    if x < 0 {
        builtin::cold_path();
        return -1;
    }
    if x > 1000 {
        builtin::unreachable();
    }
    return x + 1;
}

export fn run() {
    assert guarded(5) == 6;
}
"#;

fn compile_branch_hints(codegen_flags: Vec<String>) -> Vec<u8> {
    compile_at_o2(BRANCH_HINT_SOURCE, codegen_flags)
}

fn compile_at_o2(source: &str, codegen_flags: Vec<String>) -> Vec<u8> {
    let options = CompilerOptions {
        opt_level: OptLevel::O2,
        codegen_flags,
        ..Default::default()
    };
    compile_source_with_compiler_options(
        Path::new("codegen_flags_branch_hint_test.wado"),
        source,
        options,
    )
    .expect("compilation should succeed")
    .wasm
}

/// The function bodies of every core module in `wasm`, in order.
fn function_bodies(wasm: &[u8]) -> Vec<&[u8]> {
    Parser::new(0)
        .parse_all(wasm)
        .filter_map(|payload| match payload.expect("output should parse") {
            Payload::CodeSectionEntry(body) => {
                let range = body.range();
                Some(&wasm[range.start as usize..range.end as usize])
            }
            _ => None,
        })
        .collect()
}

fn has_branch_hint_section(wasm: &[u8]) -> bool {
    let name = b"metadata.code.branch_hint";
    wasm.windows(name.len()).any(|w| w == name)
}

#[test]
fn default_emits_branch_hint_section() {
    let wasm = compile_branch_hints(Vec::new());
    assert!(
        has_branch_hint_section(&wasm),
        "default codegen must emit the metadata.code.branch_hint custom section"
    );
}

#[test]
fn no_branch_hinting_flag_drops_every_hint() {
    let wasm = compile_branch_hints(vec!["no-branch-hinting".to_string()]);
    assert!(
        !has_branch_hint_section(&wasm),
        "`-f no-branch-hinting` must emit no metadata.code.branch_hint section"
    );
}

/// The flag measures what the hints are worth to the engine, so it must leave
/// every pass alone. `nir/load_reuse` reads the marker in a cold region.
#[test]
fn no_branch_hinting_flag_changes_no_function_body() {
    let source = include_str!("../fixtures/wir_reuse_struct_load_across_call.wado");
    let hinted = compile_at_o2(source, Vec::new());
    let unhinted = compile_at_o2(source, vec!["no-branch-hinting".to_string()]);
    assert!(has_branch_hint_section(&hinted));
    assert_eq!(function_bodies(&hinted), function_bodies(&unhinted));
}

/// Indexing a `List` lowers to `assert i < used`, whose failure path formats
/// the operands and so drags in the `Formatter` / `Inspect` stack. The
/// `"\ncondition:"` literal is part of every power-assert diagnostic template;
/// `ships_assert_diagnostic` checks for its presence in either Wasm repr the
/// literal may take, so it's a reliable proxy for "the diagnostic shipped".
const ASSERT_SOURCE: &str = r#"
export fn run() {
    let xs = [1, 2, 3] as List<i32>;
    let mut sum = 0;
    let mut i = 0;
    while i < 3 {
        sum += xs[i];
        i += 1;
    }
    assert sum == 6;
}
"#;

fn compile_assert_source(opt_level: OptLevel, codegen_flags: Vec<String>) -> Vec<u8> {
    let options = CompilerOptions {
        opt_level,
        codegen_flags,
        ..Default::default()
    };
    compile_source_with_compiler_options(
        Path::new("codegen_flags_assert_test.wado"),
        ASSERT_SOURCE,
        options,
    )
    .expect("compilation should succeed")
    .wasm
}

/// Detects the diagnostic template in either Wasm repr `const_object_globalization`
/// may hoist it into: a contiguous `array.new_data` byte segment (the marker
/// bytes appear verbatim), or a bounded-eager `array.new_fixed` (each byte is
/// its own `i32.const` instruction, so the raw bytes never appear contiguous
/// in the binary — check the disassembled text for the matching `i32.const`
/// run instead).
fn ships_assert_diagnostic(wasm: &[u8]) -> bool {
    let marker = b"\ncondition:";
    if wasm.windows(marker.len()).any(|w| w == marker) {
        return true;
    }
    let wat = wasmprinter::print_bytes(wasm).expect("disassemble wasm to WAT");
    // wasmprinter folds function-body instructions into nested S-expressions
    // (`(i32.const 10) (i32.const 99) …`) but prints a global's own init
    // expression flat, Wasm-binary-order (`i32.const 10 i32.const 99 …`),
    // since `array.new_fixed` promoted to an eager global constant. Check
    // for either.
    let folded: String = marker
        .iter()
        .map(|b| format!("(i32.const {b})"))
        .collect::<Vec<_>>()
        .join(" ");
    let flat: String = marker
        .iter()
        .map(|b| format!("i32.const {b}"))
        .collect::<Vec<_>>()
        .join(" ");
    wat.contains(&folded) || wat.contains(&flat)
}

#[test]
fn default_o2_ships_the_assert_diagnostic() {
    let wasm = compile_assert_source(OptLevel::O2, Vec::new());
    assert!(
        ships_assert_diagnostic(&wasm),
        "default -O2 must keep the power-assert diagnostic"
    );
}

#[test]
fn bare_asserts_flag_strips_the_diagnostic() {
    let with = compile_assert_source(OptLevel::O2, Vec::new());
    let without = compile_assert_source(OptLevel::O2, vec!["bare-asserts".to_string()]);
    assert!(
        !ships_assert_diagnostic(&without),
        "`-f bare-asserts` must drop the assert diagnostic, lowering it to a bare trap"
    );
    assert!(
        without.len() < with.len(),
        "`-f bare-asserts` must shrink the binary ({} >= {})",
        without.len(),
        with.len()
    );
}

#[test]
fn os_enables_bare_asserts_by_default() {
    let wasm = compile_assert_source(OptLevel::Os, Vec::new());
    assert!(
        !ships_assert_diagnostic(&wasm),
        "-Os must enable bare-asserts by default, dropping the diagnostic"
    );
}

#[test]
fn no_bare_asserts_restores_the_diagnostic_at_os() {
    let wasm = compile_assert_source(OptLevel::Os, vec!["no-bare-asserts".to_string()]);
    assert!(
        ships_assert_diagnostic(&wasm),
        "`-f no-bare-asserts` must restore the diagnostic even at -Os"
    );
}

/// Exercises every 128-bit wide-arithmetic op the codegen can emit:
/// `i64.mul_wide_u` / `mul_wide_s` (via the builtins, which `core:prelude`
/// uses for float formatting and `i128`) and `i64.add128` / `sub128`. The
/// inputs hit carry/borrow and sign edges so the `-f no-wide-arithmetic`
/// software lowering is checked against the native instructions, not just
/// happy-path values. The trailing float keeps a realistic `fpfmt` user of
/// `mul_wide_u` in the program too.
const WIDE_ARITH_SOURCE: &str = r#"
use { println, Stdout } from "core:cli";

export fn run() with Stdout {
    let [lo1, hi1] = builtin::i64_mul_wide_u(-1 as i64, 3 as i64);
    println(`${lo1} ${hi1}`);
    let [lo2, hi2] = builtin::i64_mul_wide_s(0 - 5, 7);
    println(`${lo2} ${hi2}`);
    let [lo3, hi3] = builtin::i64_add128(-1 as i64, 0, 2, 0);
    println(`${lo3} ${hi3}`);
    let [lo4, hi4] = builtin::i64_sub128(1, 5, 2, 2);
    println(`${lo4} ${hi4}`);
    println(`${3.141592653589793}`);
}
"#;

fn compile_wide_arith(codegen_flags: Vec<String>) -> Vec<u8> {
    let options = CompilerOptions {
        opt_level: OptLevel::O2,
        codegen_flags,
        ..Default::default()
    };
    compile_source_with_compiler_options(
        Path::new("wide_arith_test.wado"),
        WIDE_ARITH_SOURCE,
        options,
    )
    .expect("compilation should succeed")
    .wasm
}

const WIDE_OPS: [&str; 4] = [
    "i64.mul_wide_u",
    "i64.mul_wide_s",
    "i64.add128",
    "i64.sub128",
];

#[test]
fn default_emits_wide_arithmetic() {
    let wat = wasmprinter::print_bytes(compile_wide_arith(Vec::new())).expect("disassemble");
    for op in WIDE_OPS {
        assert!(wat.contains(op), "default codegen must emit `${op}`");
    }
}

#[test]
fn no_wide_arithmetic_flag_lowers_to_plain_i64() {
    let wat = wasmprinter::print_bytes(compile_wide_arith(vec!["no-wide-arithmetic".to_string()]))
        .expect("disassemble");
    for op in WIDE_OPS {
        assert!(
            !wat.contains(op),
            "`-f no-wide-arithmetic` must not emit `${op}` (V8 has no wide-arithmetic support)"
        );
    }
}

#[test]
fn no_wide_arithmetic_preserves_results() {
    let native = run_wasm(compile_wide_arith(Vec::new())).expect("run native");
    let soft = run_wasm(compile_wide_arith(vec!["no-wide-arithmetic".to_string()]))
        .expect("run software-lowered");
    assert!(
        !native.trapped && !soft.trapped,
        "neither build should trap"
    );
    assert!(!native.stdout.is_empty(), "expected output");
    assert_eq!(
        soft.stdout, native.stdout,
        "software wide-arithmetic must match the native instructions"
    );
}

/// The software forms return their two halves as a tuple. Once one is inlined,
/// the halves go to locals as a written destructure's would, so a 128-bit add
/// or sub allocates nothing.
#[test]
fn no_wide_arithmetic_allocates_no_tuple() {
    let source = r#"
use { println, Stdout } from "core:cli";

#[inline(never)]
fn add_sub(a: u128, b: u128) -> u128 {
    return a + b - (b - a);
}

export fn run() with Stdout {
    println(`${add_sub(builtin::black_box(3 as u128), builtin::black_box(5 as u128))}`);
}
"#;
    let options = CompilerOptions {
        opt_level: OptLevel::O2,
        codegen_flags: vec!["no-wide-arithmetic".to_string()],
        ..Default::default()
    };
    let wasm = compile_source_with_compiler_options(Path::new("u128.wado"), source, options)
        .expect("compilation should succeed")
        .wasm;
    let wat = wasmprinter::print_bytes(wasm).expect("disassemble");
    let start = wat
        .find("(func $./u128.wado/add_sub")
        .expect("add_sub is emitted");
    let body = &wat[start..];
    let body = &body[..body[1..].find("(func ").map_or(body.len(), |end| end + 1)];
    assert!(!body.contains("struct.new"), "add_sub allocates:\n{body}");
}

#[test]
fn unknown_codegen_flag_is_rejected() {
    let options = CompilerOptions {
        opt_level: OptLevel::O2,
        codegen_flags: vec!["bogus".to_string()],
        ..Default::default()
    };
    let result = compile_source_with_compiler_options(
        Path::new("codegen_flags_test.wado"),
        BRANCH_HINT_SOURCE,
        options,
    );
    let err = result.expect_err("an unknown codegen flag must fail compilation");
    assert!(
        err.to_string().contains("unknown codegen flag"),
        "expected an 'unknown codegen flag' diagnostic, got: {err}"
    );
}
