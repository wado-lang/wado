//! `wado lean` translates the functions it names, and refuses, naming the
//! function, what the translation cannot keep sound: a `&mut` place reached
//! through a second argument, and recursion. What the Lean text means is
//! checked by Lean, under `lean/`.

use crate::common::{block_on, in_memory_host};
use wado_compiler::{CompilerOptions, dump_with_options, lean::LeanError};

fn translate(source: &str, roots: &[&str]) -> Result<String, LeanError> {
    let host = in_memory_host(&[]);
    let options = CompilerOptions {
        target_world: Some("test".to_string()),
        lean_roots: roots.iter().map(ToString::to_string).collect(),
        ..CompilerOptions::default()
    };
    block_on(dump_with_options(
        source,
        &host,
        Some("entry.wado"),
        options,
        None,
    ))
    .expect("the source compiles")
    .lean
    .expect("roots were named")
}

#[test]
fn a_function_no_test_reaches_is_translated() {
    let lean = translate(
        "pub fn twice(x: i32) -> i32 { return x * 2; }\n",
        &["twice"],
    )
    .unwrap();
    assert!(
        lean.contains("def twice (x : Int32) : Wado.M (Int32) := do"),
        "{lean}"
    );
}

#[test]
fn a_lent_place_comes_back_to_the_caller() {
    let source = r#"
fn bump(n: &mut i32) { *n += 1; }
pub fn twice() -> i32 {
    let mut n = 0;
    bump(&mut n);
    bump(&mut n);
    return n;
}
"#;
    let lean = translate(source, &["twice"]).unwrap();
    assert!(
        lean.contains("def bump (n : Int32) : Wado.M (Unit × Int32) := do"),
        "{lean}"
    );
}

#[test]
fn a_loop_carries_what_it_writes_and_returns_through_its_exit() {
    let source = r#"
pub fn find(xs: List<i32>, x: i32) -> i32 {
    let mut i = 0;
    while i < xs.len() {
        if xs[i] == x { return i; }
        i += 1;
    }
    return -1;
}
"#;
    let lean = translate(source, &["find"]).unwrap();
    assert!(
        lean.contains("Wado.loop (i, «$returned») fun (i, «$returned») => do"),
        "{lean}"
    );
    assert!(lean.contains("return .done 1 (i, «$returned»)"), "{lean}");
}

#[test]
fn a_place_lent_and_read_by_reference_is_refused() {
    let source = r#"
struct P { x: i32 }
fn copy(to: &mut P, from: &P) { to.x = from.x; }
pub fn twice() {
    let mut p = P { x: 1 };
    copy(&mut p, &p);
}
"#;
    let error = translate(source, &["twice"]).unwrap_err();
    assert_eq!(error.function, "entry.wado/twice");
    assert!(error.message.contains("lends `p`"), "{error}");
}

#[test]
fn recursion_is_refused() {
    let source = "pub fn down(n: i32) -> i32 { if n == 0 { return 0; } return down(n - 1); }\n";
    let error = translate(source, &["down"]).unwrap_err();
    assert!(error.message.contains("calls itself"), "{error}");
}

#[test]
fn a_private_function_nothing_uses_is_not_there() {
    let error = translate("fn f() {}\n", &["f"]).unwrap_err();
    assert!(error.message.contains("nothing uses it"), "{error}");
}
