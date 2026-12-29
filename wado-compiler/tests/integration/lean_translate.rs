//! `wado lean` translates the functions it names, and refuses, naming the
//! function, what the translation cannot keep sound: a `&mut` place reached
//! through a second argument, and recursion. What the Lean text means is
//! checked by Lean, under `lean/`.

use crate::common::{block_on, in_memory_host};
use wado_compiler::{
    CompilerOptions, dump_with_options,
    lean::{ALLOCATOR_BUILTINS, LeanError, PRELUDE_BUILTINS},
};

/// The translation, or the first function it refused, over the allocator
/// `wado lean` translates unless told otherwise.
fn translate(source: &str, roots: &[&str]) -> Result<String, LeanError> {
    translate_with(source, roots, "freelist")
}

/// [`translate`], over `allocator`.
fn translate_with(source: &str, roots: &[&str], allocator: &str) -> Result<String, LeanError> {
    translate_options(
        source,
        CompilerOptions {
            lean_roots: roots.iter().map(ToString::to_string).collect(),
            allocator: Some(allocator.to_string()),
            ..CompilerOptions::default()
        },
    )
}

/// The test blocks of `source`, as `wado lean --tests` translates them.
fn translate_tests(source: &str) -> Result<String, LeanError> {
    translate_options(
        source,
        CompilerOptions {
            lean_tests: true,
            allocator: Some("freelist".to_string()),
            ..CompilerOptions::default()
        },
    )
}

fn translate_options(source: &str, options: CompilerOptions) -> Result<String, LeanError> {
    let host = in_memory_host(&[]);
    let options = CompilerOptions {
        target_world: Some("test".to_string()),
        ..options
    };
    let result = block_on(dump_with_options(
        source,
        &host,
        Some("entry.wado"),
        options,
        None,
    ))
    .expect("the source compiles");
    assert!(!result.rejected, "the compiler rejects the source");
    result
        .lean
        .expect("roots were named")
        .map_err(|errors| errors.0[0].clone())
}

#[test]
fn each_test_block_is_translated_with_a_guard_on_how_it_ends() {
    let lean = translate_tests(
        r#"
test "adds" { assert 1 + 1 == 2; }
#[expect_trap]
test { panic("no"); }
#[TODO]
test "later" { assert false; }
"#,
    )
    .unwrap();
    assert!(
        lean.contains("#guard Wado.passes (init *> «$test_0_adds»)"),
        "{lean}"
    );
    assert!(
        lean.contains("#guard Wado.traps (init *> «$test_trap_1»)"),
        "{lean}"
    );
    assert!(!lean.contains("$test_todo"), "{lean}");
}

/// A proof unfolds a default's holder through the simp sets the holder is
/// tagged with, never by its name, which records where the default is written.
#[test]
fn a_default_holder_is_tagged_for_the_proofs_to_unfold() {
    let lean = translate(
        r#"
fn padded(n: i32, zeros: i32 = 0) -> i32 { return n + zeros; }
fn same<T>(n: T, other: T = n) -> T { return other; }
fn call() -> i32 { return padded(1) + same(2); }
"#,
        &["call"],
    )
    .unwrap();
    let holders: Vec<&str> = (lean.lines())
        .filter(|line| line.contains("$default$"))
        .filter(|line| line.contains("def «"))
        .collect();
    assert_eq!(holders.len(), 2, "{lean}");
    for holder in holders {
        assert!(
            holder.starts_with("@[wado_step, wado_default] def "),
            "{lean}"
        );
    }
}

#[test]
fn tests_asked_of_a_module_with_none_to_check_are_refused() {
    let error = translate_tests("#[TODO]\ntest { assert false; }\n").unwrap_err();
    assert!(error.message.contains("no test block"), "{error}");
}

const RENAME: &str = r#"
pub struct Named { pub name: i32 }
pub variant Element { Ref(Named), Wildcard }
"#;

#[test]
fn a_write_through_a_binding_of_a_mut_scrutinee_reaches_the_scrutinee() {
    let source = format!(
        "{RENAME}
pub fn rename(e: &mut Element) {{
    match &mut e {{
        Ref(r) => {{ r.name = 2; }},
        _::Wildcard => (),
    }}
}}
"
    );
    let lean = translate(&source, &["rename"]).unwrap();
    assert!(
        lean.contains("    e := «./entry.wado/Element».Ref (r)\n"),
        "{lean}"
    );
}

#[test]
fn a_write_through_a_binding_beside_a_wildcard_is_refused() {
    let source = r#"
pub struct Named { pub name: i32 }
pub variant Pair { Two([Named, i32]), Wildcard }
pub fn rename(e: &mut Pair) {
    match &mut e {
        Two([r, _]) => { r.name = 2; },
        _::Wildcard => (),
    }
}
"#;
    let error = translate(source, &["rename"]).unwrap_err();
    assert!(error.message.contains("binding"), "{error}");
}

#[test]
fn a_range_pattern_over_a_128_bit_integer_is_refused() {
    let source = r#"
pub fn small(x: i128) -> bool {
    return match x { 0..<10 => true, _ => false };
}
"#;
    let error = translate(source, &["small"]).unwrap_err();
    assert!(error.message.contains("128-bit"), "{error}");
}

#[test]
fn a_write_through_a_binding_in_an_arm_that_returns_is_refused() {
    let source = format!(
        "{RENAME}
pub fn rename(e: &mut Element) -> i32 {{
    match &mut e {{
        Ref(r) => {{ r.name = 2; return 1; }},
        _::Wildcard => (),
    }}
    return 0;
}}
"
    );
    let error = translate(&source, &["rename"]).unwrap_err();
    assert!(error.message.contains("binding"), "{error}");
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
fn bump(n: &mut i32) { n += 1; }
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
    assert!(
        lean.contains(
            "← bump n\n  n := «$lent_2»\n  let («$result_3», «$lent_4») ← bump n\n  n := «$lent_4»\n  return n"
        ),
        "{lean}"
    );
}

#[test]
fn a_loop_body_is_a_definition_taking_what_it_reads_and_carrying_what_it_writes() {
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
        lean.contains(
            "(x : Int32) : Int32 × Int32 → Wado.M (Wado.Step (Int32 × Int32)) := fun (i, «$returned») => do"
        ),
        "{lean}"
    );
    assert!(
        lean.contains("Wado.loop (i, «$returned») («find$loop_1» xs x)"),
        "{lean}"
    );
    assert!(lean.contains("return .done 1 (i, «$returned»)"), "{lean}");
}

#[test]
fn a_loop_only_a_return_leaves_ends_in_a_trap() {
    let source = r#"
pub fn first_even(xs: List<i32>) -> i32 {
    let mut i = 0;
    loop {
        if xs[i] % 2 == 0 { return xs[i]; }
        i += 1;
    }
}
"#;
    let lean = translate(source, &["first_even"]).unwrap();
    assert!(lean.contains("throw .unreachable"), "{lean}");
}

#[test]
fn a_unit_payload_binds_unit() {
    let source = r#"
fn check(n: i32) -> Result<(), i32> { if n < 0 { return Err(n); } return Ok(()); }
pub fn sign(n: i32) -> i32 {
    return match check(n) {
        Ok(v) => 1,
        Err(_) => -1,
    };
}
"#;
    let lean = translate(source, &["sign"]).unwrap();
    assert!(lean.contains("let v : Unit := ()"), "{lean}");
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
    assert_eq!(error.function, "./entry.wado/twice");
    assert!(error.message.contains("lends `p`"), "{error}");
}

#[test]
fn a_place_another_argument_writes_is_lent_after_the_write() {
    let source = r#"
fn bump(v: &mut i32) -> i32 { v += 1; return v; }
fn scale(v: &mut i32, x: i32) -> i32 { return v * 10 + x; }
pub fn twice() -> i32 {
    let mut v = 0;
    let r = scale(&mut v, bump(&mut v));
    return r;
}
"#;
    let lean = translate(source, &["twice"]).unwrap();
    let bump = lean.find("← bump v").expect(&lean);
    let scale = lean.find("← scale v").expect(&lean);
    assert!(bump < scale, "{lean}");
}

#[test]
fn a_shared_place_is_read_when_the_call_runs() {
    let source = r#"
struct S { xs: List<i32>, n: i32 }
fn grow(s: &mut S) -> i32 { s.n += 1; return 5; }
fn put(xs: &mut List<i32>, v: i32) { xs.push(v); }
pub fn twice() -> i32 {
    let mut s = S { xs: [], n: 0 };
    put(&mut s.xs, grow(&mut s));
    return s.n;
}
"#;
    let lean = translate(source, &["twice"]).unwrap();
    let grow = lean.find("← grow s").expect(&lean);
    let put = lean.find("← put s.xs").expect(&lean);
    assert!(grow < put, "{lean}");
}

#[test]
fn a_lent_place_a_later_argument_replaces_is_read_when_the_call_runs() {
    let source = r#"
struct S { xs: List<i32>, n: i32 }
fn replace(s: &mut S) -> i32 { s.xs = [9]; return 0; }
fn read(xs: &List<i32>, v: i32) -> i32 { return xs.len() + v; }
pub fn twice() -> i32 {
    let mut s = S { xs: [], n: 0 };
    return read(&s.xs, replace(&mut s));
}
"#;
    let lean = translate(source, &["twice"]).unwrap();
    let replace = lean.find("← replace s").expect(&lean);
    let read = lean.find("read s.xs").expect(&lean);
    assert!(replace < read, "{lean}");
}

#[test]
fn a_lent_place_whose_holder_a_later_argument_replaces_is_read_when_the_call_runs() {
    let source = r#"
struct S { xs: List<i32>, n: i32 }
fn replace(s: &mut S) -> i32 { s = S { xs: [9], n: 1 }; return 0; }
fn read(xs: &List<i32>, v: i32) -> i32 { return xs.len() + v; }
pub fn twice() -> i32 {
    let mut s = S { xs: [], n: 0 };
    return read(&s.xs, replace(&mut s));
}
"#;
    let lean = translate(source, &["twice"]).unwrap();
    let replace = lean.find("← replace s").expect(&lean);
    let read = lean.find("read s.xs").expect(&lean);
    assert!(replace < read, "{lean}");
}

#[test]
fn a_value_holding_a_reference_to_a_lent_place_is_refused() {
    let source = r#"
struct P { x: i32 }
struct H { r: &P }
fn read(p: &mut P, h: H) -> i32 { p.x = 2; return h.r.x; }
pub fn run() -> i32 { let mut p = P { x: 1 }; return read(&mut p, H { r: &p }); }
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("lends `p`"), "{error}");
}

#[test]
fn a_value_holding_a_reference_a_later_argument_writes_is_refused() {
    let source = r#"
struct H { r: &List<i32> }
fn grow(xs: &mut List<i32>) -> i32 { xs.push(1); return 0; }
fn read(h: H, v: i32) -> i32 { return h.r.len() + v; }
pub fn run() -> i32 { let mut xs: List<i32> = []; return read(H { r: &xs }, grow(&mut xs)); }
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`xs`"), "{error}");
}

#[test]
fn a_cell_is_read_and_written_in_mem_through_every_copy() {
    let source = r#"
pub fn run() -> i32 { let a = Shared::new(1); let b = a; b.value += 1; return a.value; }
"#;
    let lean = translate(source, &["run"]).unwrap();
    assert!(
        lean.contains("let b : (Wado.Shared Int32) := a\n  Wado.shared_set b ((← Wado.shared_get b) + (1 : Int32))\n  return (← Wado.shared_get a)"),
        "{lean}"
    );
}

#[test]
fn a_list_of_cells_is_translated() {
    let source = r#"
pub fn run() -> i32 {
    let xs: List<Shared<i32>> = [Shared::new(1)];
    return xs[0].value;
}
"#;
    translate(source, &["run"]).unwrap();
}

#[test]
fn a_cell_of_a_struct_is_refused() {
    let source = r#"
struct P { x: i32 }
pub fn run() -> i32 { let p = Shared::new(P { x: 1 }); return p.value.x; }
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("a `Shared` of"), "{error}");
}

#[test]
fn a_reference_last_read_before_its_place_is_written_is_translated() {
    let source = r#"
struct P { x: i32 }
pub fn run() -> i32 { let mut p = P { x: 1 }; let r = &p; let v = r.x; p.x = 2; return v + p.x; }
"#;
    translate(source, &["run"]).unwrap();
}

#[test]
fn a_value_copied_beside_a_reference_is_not_held_by_it() {
    let source = r#"
struct P { x: i32 }
struct H { r: &P, n: i32 }
pub fn run() -> i32 {
    let mut p = P { x: 1 };
    let q = P { x: 5 };
    let h = H { r: &q, n: p.x };
    p.x = 2;
    return h.r.x + h.n;
}
"#;
    translate(source, &["run"]).unwrap();
}

#[test]
fn a_reference_returned_through_a_struct_passed_by_value_is_refused() {
    let source = r#"
struct P { x: i32 }
fn own(p: P) -> &P { yield &p; }
pub fn run() -> i32 { let mut p = P { x: 1 }; let r = &own(p); p.x = 2; return r.x; }
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`r`"), "{error}");
}

#[test]
fn a_struct_lent_and_passed_by_value_to_one_call_is_refused() {
    let source = r#"
struct P { x: i32 }
fn own(p: P) -> &P { yield &p; }
fn lend(a: &mut P, b: &P) -> i32 { a.x = 9; return b.x; }
pub fn run() -> i32 { let mut p = P { x: 1 }; return lend(&mut p, &own(p)); }
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("lends `p`"), "{error}");
}

#[test]
fn a_copy_of_a_reference_read_after_its_place_is_written_is_refused() {
    let source = r#"
struct P { x: i32 }
pub fn run() -> i32 { let mut p = P { x: 1 }; let r = &p; let s = r; p.x = 2; return s.x; }
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`s`"), "{error}");
}

#[test]
fn a_reference_stored_in_a_struct_read_after_its_place_is_written_is_refused() {
    let source = r#"
struct P { x: i32 }
struct H { r: &P }
pub fn run() -> i32 { let mut p = P { x: 1 }; let r = &p; let h = H { r }; p.x = 2; return h.r.x; }
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`h`"), "{error}");
}

#[test]
fn a_reference_read_in_a_later_pass_after_its_place_is_written_is_refused() {
    let source = r#"
struct P { x: i32 }
pub fn run() -> i32 {
    let mut p = P { x: 1 };
    let r = &p;
    let mut total = 0;
    for let _ of 0..<2 { total += r.x; p.x += 1; }
    return total;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`r`"), "{error}");
}

#[test]
fn a_copy_of_a_reference_taken_later_in_a_loop_read_after_its_place_is_written_is_refused() {
    let source = r#"
struct P { x: i32 }
pub fn run() -> i32 {
    let mut p = P { x: 1 };
    let q = P { x: 0 };
    let mut r = &q;
    let mut s = &q;
    for let _ of 0..<2 { s = r; r = &p; }
    p.x = 2;
    return s.x;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`s`"), "{error}");
}

#[test]
fn a_reference_passed_ahead_of_an_argument_writing_its_place_is_refused() {
    let source = r#"
struct P { x: i32 }
fn set(p: &mut P) -> i32 { p.x = 2; return 0; }
fn read(r: &P, _n: i32) -> i32 { return r.x; }
pub fn run() -> i32 {
    let mut p = P { x: 1 };
    let r = &p;
    return read(r, set(&mut p));
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`r`"), "{error}");
}

#[test]
fn a_reference_passed_to_the_call_writing_its_place_is_refused() {
    let source = r#"
struct P { x: i32 }
fn update(p: &mut P, r: &P) -> i32 { p.x = 2; return r.x; }
pub fn run() -> i32 {
    let mut p = P { x: 1 };
    let r = &p;
    return update(&mut p, r);
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`r`"), "{error}");
}

#[test]
fn a_reference_a_block_yields_ahead_of_an_argument_writing_its_place_is_refused() {
    let source = r#"
struct P { x: i32 }
fn set(p: &mut P) -> i32 { p.x = 2; return 0; }
fn read(r: &P, _n: i32) -> i32 { return r.x; }
pub fn run() -> i32 {
    let mut p = P { x: 1 };
    let q = P { x: 0 };
    let r = &p;
    let n = read(if true { let s = r; s } else { &q }, set(&mut p));
    return n;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`s`"), "{error}");
}

#[test]
fn a_copy_of_a_match_bound_reference_read_after_its_place_is_written_is_refused() {
    let source = r#"
struct P { x: i32 }
pub fn run() -> i32 {
    let mut p = P { x: 1 };
    let o: Option<&P> = Option::Some(&p);
    let mut s = &P { x: 0 };
    match o {
        Some(v) => { s = v; },
        null => {},
    }
    p.x = 2;
    return s.x;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`s`"), "{error}");
}

#[test]
fn a_reference_copied_to_itself_many_times_is_judged() {
    let copies = "r = r; ".repeat(64);
    let source = format!(
        r#"
struct P {{ x: i32 }}
pub fn run() -> i32 {{
    let mut p = P {{ x: 1 }};
    let mut r = &p;
    {copies}
    p.x = 2;
    return r.x;
}}
"#
    );
    let error = translate(&source, &["run"]).unwrap_err();
    assert!(error.message.contains("`r`"), "{error}");
}

#[test]
fn a_reference_held_through_another_reference_is_refused_once_written() {
    let source = r#"
struct P { x: i32 }
pub fn run() -> i32 { let mut p = P { x: 1 }; let rr = &&p; p.x = 2; return rr.x; }
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`rr`"), "{error}");
}

#[test]
fn a_reference_stored_into_a_field_is_refused_once_written() {
    let source = r#"
struct P { x: i32 }
struct H { r: &P }
pub fn run() -> i32 {
    let p = P { x: 0 };
    let mut q = P { x: 1 };
    let mut h = H { r: &p };
    h.r = &q;
    q.x = 2;
    return h.r.x;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`h`"), "{error}");
}

#[test]
fn a_reference_a_call_stores_into_a_lent_place_is_refused_once_written() {
    let source = r#"
struct P { x: i32 }
struct H { r: &P }
fn put(h: &mut H, r: &P) { h.r = r; }
pub fn run() -> i32 {
    let p = P { x: 0 };
    let mut q = P { x: 1 };
    let mut h = H { r: &p };
    put(&mut h, &q);
    q.x = 2;
    return h.r.x;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`h`"), "{error}");
}

#[test]
fn a_reference_stored_while_an_assignment_runs_is_refused_once_it_writes() {
    let source = r#"
struct P { x: i32 }
struct H { r: &P }
fn put(h: &mut H, r: &P) -> i32 { h.r = r; return 2; }
pub fn run() -> i32 {
    let p = P { x: 0 };
    let mut q = P { x: 1 };
    let mut h = H { r: &p };
    q.x = put(&mut h, &q);
    return h.r.x;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`h`"), "{error}");
}

#[test]
fn a_reference_parameter_given_a_local_place_is_refused_once_it_is_written() {
    let source = r#"
pub struct P { x: i32 }
pub fn run(mut r: &P) -> i32 {
    let mut p = P { x: 1 };
    r = &p;
    p.x = 2;
    return r.x;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`r`"), "{error}");
}

#[test]
fn a_lent_place_assigned_another_takes_its_value() {
    let source = r#"
pub struct P { x: i32 }
pub fn take(a: &mut P, b: &P) { a = b; a.x = 2; }
"#;
    let lean = translate(source, &["take"]).unwrap();
    assert!(
        lean.contains("  a := b\n  a := { a with x := (2 : Int32) }\n"),
        "{lean}"
    );
}

#[test]
fn a_move_out_of_an_affine_variant_is_refused() {
    let source = r#"
affine variant V { A, B }
impl Drop for V { fn drop(self) {} }
fn take(_v: V) {}
pub fn run() {
    let v = V::A;
    take(move v);
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("a move out of"), "{error}");
}

#[test]
fn a_reference_a_lending_call_returns_is_refused_once_a_later_field_writes() {
    let source = r#"
struct P { x: i32 }
struct H { r: &P, n: i32 }
fn view(p: &mut P) -> &P { yield &*p; }
fn bump(p: &mut P) -> i32 { p.x += 1; return 0; }
pub fn run() -> i32 {
    let mut p = P { x: 1 };
    let h = H { r: &view(&mut p), n: bump(&mut p) };
    return h.r.x + h.n;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`h`"), "{error}");
}

#[test]
fn a_reference_an_earlier_field_takes_is_refused_once_a_later_field_writes() {
    let source = r#"
struct P { x: i32 }
struct H { r: &P, n: i32 }
fn bump(p: &mut P) -> i32 { p.x += 1; return 0; }
pub fn run() -> i32 {
    let mut p = P { x: 1 };
    let h = H { r: &p, n: bump(&mut p) };
    return h.r.x + h.n;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`h`"), "{error}");
}

#[test]
fn a_reference_given_in_an_inner_loop_is_refused_once_the_outer_loop_writes() {
    let source = r#"
struct P { x: i32 }
pub fn run() -> i32 {
    let q = P { x: 0 };
    let mut p = P { x: 0 };
    let mut r = &q;
    let mut i = 0;
    loop {
        p.x = i;
        if i == 1 { break; }
        loop { r = &p; break; }
        i += 1;
    }
    return r.x;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`r`"), "{error}");
}

#[test]
fn a_nested_constructor_pattern_is_grouped() {
    let source = r#"
pub fn inner(o: Option<Option<i32>>) -> i32 {
    return match o { Some(Some(n)) => n, _ => 0 };
}
"#;
    let lean = translate(source, &["inner"]).unwrap();
    assert!(lean.contains(".Some (n))"), "{lean}");
}

#[test]
fn a_tuple_pattern_of_too_many_alternatives_is_refused() {
    let either = "_::A | _::B";
    let elements = [either; 11].join(", ");
    let source = format!(
        "pub enum E {{ A, B }}\npub fn all(t: [E, E, E, E, E, E, E, E, E, E, E]) -> i32 {{\n    \
         return match t {{ [{elements}] => 1 }};\n}}\n"
    );
    let error = translate(&source, &["all"]).unwrap_err();
    assert!(error.message.contains("1024 alternatives"), "{error}");
}

#[test]
fn an_affine_value_a_projection_lends_and_drops_is_translated() {
    let source = r#"
affine struct Held { n: i32 }
impl Drop for Held { fn drop(self) {} }
fn made(n: i32) -> &Held { yield &Held { n }; }
fn held(n: i32) -> &Held { yield &made(n); }
fn read(h: &Held) -> i32 { return h.n; }
pub fn run() -> i32 { return read(&held(3)); }
"#;
    let lean = translate(source, &["run"]).unwrap();
    let read = lean.find("← read").expect(&lean);
    let finish = lean.rfind("← «held$finish»").expect(&lean);
    assert!(read < finish, "{lean}");
}

#[test]
fn a_projection_whose_own_argument_writes_the_place_is_translated() {
    let source = r#"
struct P { x: i32 }
fn bump(p: &mut P) -> i32 { p.x += 1; return 0; }
fn pick(_n: i32, p: &P) -> &P { yield &p; }
pub fn run() -> i32 { let mut p = P { x: 1 }; return pick(bump(&mut p), &p).x; }
"#;
    translate(source, &["run"]).unwrap();
}

#[test]
fn a_reference_a_call_derives_from_a_lent_argument_is_refused_once_written() {
    let source = r#"
struct P { x: i32 }
struct H { r: &P }
fn put(h: &mut H, p: &mut P) { h.r = &*p; }
pub fn run() -> i32 {
    let first = P { x: 0 };
    let mut p = P { x: 1 };
    let mut h = H { r: &first };
    put(&mut h, &mut p);
    p.x = 2;
    return h.r.x;
}
"#;
    let error = translate(source, &["run"]).unwrap_err();
    assert!(error.message.contains("`h`"), "{error}");
}

#[test]
fn a_projection_beside_an_argument_writing_its_place_is_called_after_the_write() {
    let source = r#"
struct P { x: i32 }
fn keep(p: &P) -> &P { yield &p; }
fn bump(p: &mut P) -> i32 { p.x = 2; return 0; }
fn read(p: &P, _ignored: i32) -> i32 { return p.x; }
pub fn run() -> i32 { let mut p = P { x: 1 }; return read(&keep(&p), bump(&mut p)); }
"#;
    let lean = translate(source, &["run"]).unwrap();
    let bump = lean.find("← bump p").expect(&lean);
    let keep = lean.find("← keep p").expect(&lean);
    assert!(bump < keep, "{lean}");
}

#[test]
fn an_unset_slot_of_an_array_of_references_traps_when_read() {
    let source = r#"
struct P { x: i32 }
pub fn run() -> i32 { let a = builtin::array_new::<P>(1); return builtin::array_get_value(&a, 0).x; }
"#;
    let lean = translate(source, &["run"]).unwrap();
    assert!(lean.contains("(Array (Option «./entry.wado/P»))"), "{lean}");
}

#[test]
fn a_tuple_element_is_written_through_the_pairs_lean_nests() {
    let source = "pub fn first() -> i32 { let mut t = [1, 2, 3]; t.1 = 5; return t.1; }\n";
    let lean = translate(source, &["first"]).unwrap();
    assert!(
        lean.contains("t := { t with snd := { t.snd with fst := (5 : Int32) } }"),
        "{lean}"
    );
}

#[test]
fn a_name_the_translation_reads_is_never_a_local() {
    let source = r#"
struct P { x: i32 }
#[allow(shadowed_name)]
pub fn pick(default: i32, value_1: i32, some: i32, Option: i32) -> i32 {
    let x = match default { 0 => value_1, _ => 2 };
    let ps: List<P> = [P { x: some }];
    return x + ps.len() + Option;
}
"#;
    let lean = translate(source, &["pick"]).unwrap();
    assert!(
        lean.contains(
            "def pick («default$» : Int32) (value_1 : Int32) («some$» : Int32) («Option$» : Int32)"
        ),
        "{lean}"
    );
    assert!(lean.contains("let mut «$value_"), "{lean}");
}

#[test]
fn an_enum_is_ordered_by_its_declaration() {
    let source = r#"
pub enum E { A, B }
pub fn before(a: E, b: E) -> bool { return a < b; }
"#;
    let lean = translate(source, &["before"]).unwrap();
    assert!(lean.contains("(decide (a.ctorIdx < b.ctorIdx))"), "{lean}");
}

#[test]
fn a_renamed_local_and_a_minted_name_never_meet() {
    let source = r#"
pub fn pick(x: i32) -> i32 {
    let value = 10;
    #[allow(shadowed_name)]
    let y = if x > 0 { let value = 20; value } else { 30 };
    return value + y;
}
"#;
    let lean = translate(source, &["pick"]).unwrap();
    assert!(lean.contains("let «value$"), "{lean}");
    assert!(lean.contains("let mut «$value_"), "{lean}");
}

#[test]
fn a_reference_held_while_its_place_is_written_is_refused() {
    let source = r#"
struct P { x: i32 }
pub fn later() -> i32 { let mut p = P { x: 1 }; let r = &p; p.x = 2; return r.x; }
"#;
    let error = translate(source, &["later"]).unwrap_err();
    assert!(error.message.contains("`r` holds a `&`"), "{error}");
}

#[test]
fn a_reference_is_held_past_writes_before_it_and_to_other_fields() {
    let source = r#"
struct P { x: List<i32>, n: i32 }
pub fn later() -> i32 {
    let mut p = P { x: [1], n: 0 };
    p.x.push(2);
    let r = &p.x;
    p.n = 3;
    return r.len() + p.n;
}
"#;
    translate(source, &["later"]).unwrap();
}

#[test]
fn a_guard_runs_only_where_its_pattern_holds() {
    let source =
        "pub fn pick(n: i32) -> i32 { return match n { 1 && 1 / n == 1 => 1, _ => 2 }; }\n";
    let lean = translate(source, &["pick"]).unwrap();
    let test = lean.find("== 0 && («$scrutinee").expect(&lean);
    let guard = lean.find("Wado.WDiv.div").expect(&lean);
    assert!(test < guard, "{lean}");
}

#[test]
fn a_global_whose_initializer_reaches_memory_is_refused() {
    let source = r#"
global ADDR: i32 = builtin::realloc(0, 0, 1, 1);
pub fn addr() -> i32 { return ADDR; }
"#;
    let error = translate(source, &["addr"]).unwrap_err();
    assert!(error.message.contains("linear memory"), "{error}");
}

#[test]
fn a_type_that_holds_itself_is_refused() {
    let source = r#"
pub struct Node { pub value: i32, pub next: Option<Node> }
pub fn head(n: Node) -> i32 { return n.value; }
"#;
    let error = translate(source, &["head"]).unwrap_err();
    assert!(error.message.contains("holds itself"), "{error}");
}

#[test]
fn recursion_is_refused() {
    let source = "pub fn down(n: i32) -> i32 { if n == 0 { return 0; } return down(n - 1); }\n";
    let error = translate(source, &["down"]).unwrap_err();
    assert!(error.message.contains("calls itself"), "{error}");
}

/// The names `lean/Wado/Prelude.lean` defines in `namespace`, in its order.
fn prelude_defines(namespace: &str) -> Vec<String> {
    let prelude = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../lean/Wado/Prelude.lean"
    ))
    .unwrap();
    let (_, inside) = prelude
        .split_once(&format!("namespace {namespace}\n"))
        .unwrap();
    let (inside, _) = inside.split_once(&format!("end {namespace}\n")).unwrap();
    inside
        .lines()
        .filter_map(|line| {
            line.strip_prefix("def ")
                .or_else(|| line.strip_prefix("abbrev "))
        })
        .map(|rest| rest.split_whitespace().next().unwrap().to_string())
        .collect()
}

#[test]
fn the_builtins_translated_are_those_the_prelude_defines() {
    let translated: Vec<_> = PRELUDE_BUILTINS.iter().map(|b| b.name()).collect();
    assert_eq!(prelude_defines("Builtin"), translated);
}

#[test]
fn realloc_runs_the_allocator_the_build_selects() {
    let source = "pub fn block() -> i32 { return builtin::realloc(0, 0, 1, 1); }\n";
    for allocator in ["debug", "freelist"] {
        let lean = translate_with(source, &["block"], allocator).unwrap();
        let name = format!("«core:allocator/{allocator}_realloc»");
        assert!(
            lean.contains(&format!("Wado.Builtin.realloc {name}")),
            "{lean}"
        );
        assert!(lean.contains(&format!("def {name}")), "{lean}");
        assert!(lean.contains("Wado.Allocator.i32_store"), "{lean}");
    }
    let debug = translate_with(source, &["block"], "debug").unwrap();
    assert!(debug.contains("Wado.Allocator.memory_fill"), "{debug}");
}

#[test]
fn the_allocator_builtins_are_those_the_prelude_defines() {
    let translated: Vec<_> = ALLOCATOR_BUILTINS.iter().map(|b| b.name()).collect();
    assert_eq!(prelude_defines("Allocator"), translated);
}

#[test]
fn unreachable_traps_whatever_the_function_returns() {
    let source = r#"
pub fn f(x: i32) -> i32 { if x > 0 { return x; } unreachable(); }
pub fn g(x: i32) -> i32 { if x > 0 { return x; } builtin::unreachable(); }
"#;
    let lean = translate(source, &["f", "g"]).unwrap();
    assert_eq!(lean.matches("throw .unreachable").count(), 2, "{lean}");
}

#[test]
fn a_mutable_global_is_written_where_a_block_ends() {
    let source = r#"
global mut count: i32 = 0;
pub fn f(n: i32, x: i32) -> i32 {
    for let _ of 0..<n { count += 1; }
    match x { 1 => count = 5, _ => count = 7 }
    return count;
}
"#;
    let lean = translate(source, &["f"]).unwrap();
    let set = "Wado.global_set (α := Int32) \"./entry.wado/count\"";
    assert!(
        lean.contains(&format!(".Some (_) =>\n    {set} ((← (Wado.global_get")),
        "{lean}"
    );
    assert!(
        lean.contains(&format!(
            "then\n    {set} (5 : Int32)\n  else\n    {set} (7 : Int32)\n"
        )),
        "{lean}"
    );
}

#[test]
fn a_mutable_global_lives_in_memory() {
    let source = r#"
global mut count: i32 = 5;
pub fn bump() -> i32 { count += 1; return count; }
"#;
    let lean = translate(source, &["bump"]).unwrap();
    assert!(
        lean.contains("Wado.global_set (α := Int32) \"./entry.wado/count\""),
        "{lean}"
    );
    assert!(
        lean.contains("(Wado.global_get \"./entry.wado/count\" count)"),
        "{lean}"
    );
}

#[test]
fn a_mutable_global_of_another_type_than_an_integer_is_refused() {
    let source = r#"
global mut on: bool = false;
pub fn flip() -> bool { on = !on; return on; }
"#;
    let error = translate(source, &["flip"]).unwrap_err();
    assert!(error.message.contains("a mutable global of"), "{error}");
}

#[test]
fn init_runs_the_initializer_of_a_global_only_written() {
    let source = r#"
fn seed() -> i32 { return 7; }
global mut g: i32 = seed();
pub fn set() { g = 1; }
"#;
    let lean = translate(source, &["set"]).unwrap();
    assert!(
        lean.contains(
            "def init : Wado.M Unit := do\n  Wado.global_set (α := Int32) \"./entry.wado/g\" (← g)\n"
        ),
        "{lean}"
    );
}

#[test]
fn a_global_only_written_whose_initializer_reaches_memory_is_refused() {
    let source = r#"
fn seed() -> i32 { return builtin::realloc(0, 0, 1, 4); }
global mut g: i32 = seed();
pub fn set() { g = 1; }
"#;
    let error = translate(source, &["set"]).unwrap_err();
    assert!(error.message.contains("it reaches `g`"), "{error}");
}

#[test]
fn a_name_lean_reads_as_a_token_is_quoted() {
    let source = "pub fn meta() -> i32 { return 1; }\npub fn run() -> i32 { return meta(); }\n";
    let lean = translate(source, &["run"]).unwrap();
    assert!(lean.contains("def «meta» :"), "{lean}");
}

#[test]
fn a_builtin_the_prelude_lacks_is_refused() {
    let source = "pub fn bits(x: i32) -> i32 { return i32::popcnt(x); }\n";
    let error = translate(source, &["bits"]).unwrap_err();
    assert!(error.message.contains("i32_popcnt"), "{error}");
}

#[test]
fn a_unit_payload_is_evaluated() {
    let source = r#"
fn check(d: i32) { let _q = 1 / d; }
pub fn wrap(d: i32) -> Result<(), i32> { return Ok(check(d)); }
"#;
    let lean = translate(source, &["wrap"]).unwrap();
    assert!(lean.contains("← check d"), "{lean}");
}

#[test]
fn a_binding_before_a_panic_is_kept() {
    let source = r#"pub fn stop(d: i32) { let _q = 1 / d; panic("stop"); }"#;
    let lean = translate(source, &["stop"]).unwrap();
    let div = lean.find("Wado.WDiv.div").expect(&lean);
    let panic = lean.find("throw .panic").expect(&lean);
    assert!(div < panic, "{lean}");
}

#[test]
fn a_private_function_nothing_uses_is_translated() {
    let lean = translate("fn f() {}\n", &["f"]).unwrap();
    assert!(lean.contains("def f : Wado.M (Unit) := do"), "{lean}");
}

#[test]
fn a_function_the_entry_module_lacks_is_refused() {
    let error = translate("fn f() {}\n", &["g"]).unwrap_err();
    assert!(error.message.contains("no such function"), "{error}");
}
