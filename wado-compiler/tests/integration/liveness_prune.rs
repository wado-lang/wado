//! The resolved TIR keeps a stdlib function only where the program may call
//! it, and an impl's method only where the program holds the impl's type.

use crate::dump_tir_resolved::resolved_modules_of;

fn keeps(source: &str, declared: &str) -> bool {
    (resolved_modules_of(source).iter()).any(|text| text.contains(declared))
}

const HEX_OF_I8: &str = "fn \"i8^core:prelude/traits.wado/UpperHex::fmt_upper_hex\"";
const HEX_OF_I16: &str = "fn \"i16^core:prelude/traits.wado/UpperHex::fmt_upper_hex\"";

#[test]
fn a_hole_keeps_its_format_for_the_types_held() {
    let formats = "export fn run() { let n: i8 = 10; assert `${n:X}` == \"A\"; }";
    assert!(keeps(formats, HEX_OF_I8));
    assert!(!keeps(formats, HEX_OF_I16));

    let holds = "export fn run() { let n: i8 = 10; assert n == 10; }";
    assert!(!keeps(holds, HEX_OF_I8));
}

#[test]
fn a_public_stdlib_function_is_kept_only_where_it_is_called() {
    let function = "fn eq_constant_time<";
    assert!(!keeps("export fn run() {}", function));
    let calls = "export fn run() { assert eq_constant_time(&\"a\", &\"a\"); }";
    assert!(keeps(calls, function));
}
