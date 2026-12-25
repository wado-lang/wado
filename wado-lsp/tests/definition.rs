//! Integration tests for `Engine::definition` — LSP go-to-definition coverage
//! across parameters, locals, items, types, method calls, imports, effects,
//! and file-path jumps.

use wado_lsp::test_support::{self, TEST_PATH};
use wado_lsp::{DefinitionResult, Position};

async fn def_at(source: &str, line: u32, character: u32) -> Option<DefinitionResult> {
    def_at_in(&[(TEST_PATH, source)], TEST_PATH, line, character).await
}

async fn def_at_in(
    files: &[(&str, &str)],
    entry: &str,
    line: u32,
    character: u32,
) -> Option<DefinitionResult> {
    let doc = test_support::open_files(files, entry);
    doc.engine
        .definition(&doc.uri, Position { line, character }, &doc.host)
        .await
}

fn assert_range(result: &DefinitionResult, line: u32, start: u32, end: u32) {
    assert_eq!(result.range.start.line, line, "start line");
    assert_eq!(result.range.start.character, start, "start char");
    assert_eq!(result.range.end.line, line, "end line");
    assert_eq!(result.range.end.character, end, "end char");
}

#[test]
fn param_definition() {
    futures::executor::block_on(async {
        let source = "fn add(a: i32, b: i32) -> i32 {\n    return a + b;\n}\n";
        let result = def_at(source, 1, 11)
            .await
            .expect("definition of a in body");
        assert_eq!(result.range.start.line, 0);
        assert_eq!(result.range.start.character, 7);
        assert_eq!(result.range.end.character, 8);
    });
}

#[test]
fn local_var_definition() {
    futures::executor::block_on(async {
        let source = "fn f() -> i32 {\n    let x: i32 = 1;\n    return x;\n}\n";
        let result = def_at(source, 2, 11)
            .await
            .expect("definition of x in return");
        assert_eq!(result.range.start.line, 1);
        assert_eq!(result.range.start.character, 8);
        assert_eq!(result.range.end.character, 9);
    });
}

#[test]
fn shadow_resolution() {
    futures::executor::block_on(async {
        let source = "fn f() -> i32 {\n    let x = 1;\n    let x = x + 1;\n    return x;\n}\n";
        let result = def_at(source, 2, 12)
            .await
            .expect("RHS x resolves to outer let");
        assert_eq!(result.range.start.line, 1);
        assert_eq!(result.range.start.character, 8);
        assert_eq!(result.range.end.character, 9);
    });
}

#[test]
fn item_definition() {
    futures::executor::block_on(async {
        let source =
            "fn helper() -> i32 {\n    return 1;\n}\nfn run() -> i32 {\n    return helper();\n}\n";
        let result = def_at(source, 4, 11)
            .await
            .expect("call-site resolves to fn helper");
        assert_eq!(result.range.start.line, 0);
        assert_eq!(result.range.start.character, 3);
        assert_eq!(result.range.end.character, 9);
    });
}

#[test]
fn struct_destructuring_binding_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Point { x: i32, y: i32 }\n",
            "fn f(p: Point) -> i32 {\n",
            "    let { x, y } = p;\n",
            "    return x + y;\n",
            "}\n",
        );
        let result = def_at(source, 3, 11).await.expect("use of destructured x");
        assert_eq!(result.range.start.line, 2);
        assert_eq!(result.range.start.character, 10);
        assert_eq!(result.range.end.character, 11);
    });
}

#[test]
fn tuple_destructuring_binding_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn f() -> i32 {\n",
            "    let [a, b] = [1, 2];\n",
            "    return a + b;\n",
            "}\n",
        );
        let result = def_at(source, 2, 11).await.expect("use of a");
        assert_eq!(result.range.start.line, 1);
        assert_eq!(result.range.start.character, 9);
        assert_eq!(result.range.end.character, 10);
    });
}

#[test]
fn closure_param_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn f() -> i32 {\n",
            "    let g = |x: i32| x + 1;\n",
            "    return g(1);\n",
            "}\n",
        );
        let result = def_at(source, 1, 21).await.expect("use of x in body");
        assert_eq!(result.range.start.line, 1);
        assert_eq!(result.range.start.character, 13);
        assert_eq!(result.range.end.character, 14);
    });
}

#[test]
fn closure_capture_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn f() -> i32 {\n",
            "    let outer = 10;\n",
            "    let g = |x: i32| x + outer;\n",
            "    return g(1);\n",
            "}\n",
        );
        let result = def_at(source, 2, 25).await.expect("capture of outer");
        assert_eq!(result.range.start.line, 1);
        assert_eq!(result.range.start.character, 8);
        assert_eq!(result.range.end.character, 13);
    });
}

#[test]
fn if_let_binding_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn f(opt: Option<i32>) -> i32 {\n",
            "    if let Some(v) = opt {\n",
            "        return v;\n",
            "    }\n",
            "    return 0;\n",
            "}\n",
        );
        let result = def_at(source, 2, 15).await.expect("use of v");
        assert_eq!(result.range.start.line, 1);
        assert_eq!(result.range.start.character, 16);
        assert_eq!(result.range.end.character, 17);
    });
}

#[test]
fn match_arm_binding_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn f(opt: Option<i32>) -> i32 {\n",
            "    return match opt {\n",
            "        Some(v) => v,\n",
            "        null => 0,\n",
            "    };\n",
            "}\n",
        );
        let result = def_at(source, 2, 19).await.expect("use of v in arm");
        assert_eq!(result.range.start.line, 2);
        assert_eq!(result.range.start.character, 13);
        assert_eq!(result.range.end.character, 14);
    });
}

#[test]
fn while_let_binding_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn f(mut opt: Option<i32>) -> i32 {\n",
            "    while let Some(v) = opt {\n",
            "        return v;\n",
            "    }\n",
            "    return 0;\n",
            "}\n",
        );
        let result = def_at(source, 2, 15).await.expect("use of v in body");
        assert_range(&result, 1, 19, 20);
    });
}

#[test]
fn for_of_binding_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn f(items: List<i32>) -> i32 {\n",
            "    let mut total = 0;\n",
            "    for let item of items {\n",
            "        total = total + item;\n",
            "    }\n",
            "    return total;\n",
            "}\n",
        );
        let result = def_at(source, 3, 25).await.expect("use of item in body");
        assert_range(&result, 2, 12, 16);
    });
}

#[test]
fn for_of_keyword_does_not_resolve_to_synthetic_iter() {
    // Cursor on the `for` keyword of `for let item of items { ... }` must
    // never resolve to the elaborator's synthetic `$iter_N` local. The user
    // never typed that name; surfacing it in jump-to-def / hover leaks
    // compiler internals into the editor.
    futures::executor::block_on(async {
        let source = concat!(
            "fn f(items: List<i32>) -> i32 {\n",
            "    let mut total = 0;\n",
            "    for let item of items {\n",
            "        total = total + item;\n",
            "    }\n",
            "    return total;\n",
            "}\n",
        );
        // Cursor on the `f` of `for` (line 2 col 4). The cursor should
        // either resolve to nothing or to the loop variable binding — never
        // to a synthetic helper local nor to the `.into_iter()` / `.next()`
        // method defs in `core:prelude/array.wado`. The bug being fixed
        // dragged the click into core stdlib (the synthetic `MethodCall`
        // reused `for_of.id` as its `method_id`, planting a use→def edge
        // there).
        if let Some(r) = def_at(source, 2, 4).await {
            assert!(
                r.uri == "file:///test.wado",
                "cursor on `for` should not jump out of the source file: {r:?}"
            );
        }
    });
}

#[test]
fn c_style_for_binding_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn f() -> i32 {\n",
            "    let mut sum = 0;\n",
            "    for let mut i = 0; i < 10; i += 1 {\n",
            "        sum = sum + i;\n",
            "    }\n",
            "    return sum;\n",
            "}\n",
        );
        let result = def_at(source, 3, 20).await.expect("use of i in body");
        assert_range(&result, 2, 16, 17);
    });
}

#[test]
fn match_or_pattern_binding_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "variant Sign { Pos(i32), Neg(i32), Zero }\n",
            "fn f(s: Sign) -> i32 {\n",
            "    return match s {\n",
            "        Pos(n) | Neg(n) => n,\n",
            "        _::Zero => 0,\n",
            "    };\n",
            "}\n",
        );
        let result = def_at(source, 3, 27).await.expect("use of n in arm body");
        assert_range(&result, 3, 12, 13);
    });
}

#[test]
fn struct_type_in_param_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Point { x: i32, y: i32 }\n",
            "fn f(p: Point) -> i32 {\n",
            "    return p.x;\n",
            "}\n",
        );
        let result = def_at(source, 1, 9).await.expect("Point in param type");
        assert_range(&result, 0, 7, 12);
    });
}

#[test]
fn struct_type_in_literal_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Point { x: i32, y: i32 }\n",
            "fn f() -> Point {\n",
            "    return Point { x: 1, y: 2 };\n",
            "}\n",
        );
        let result = def_at(source, 2, 13).await.expect("Point in literal");
        assert_range(&result, 0, 7, 12);
    });
}

#[test]
fn struct_type_in_return_annotation_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Point { x: i32, y: i32 }\n",
            "fn origin() -> Point {\n",
            "    return Point { x: 0, y: 0 };\n",
            "}\n",
        );
        let result = def_at(source, 1, 16).await.expect("Point in return type");
        assert_range(&result, 0, 7, 12);
    });
}

#[test]
fn struct_field_access_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Point { x: i32, y: i32 }\n",
            "fn f(p: Point) -> i32 {\n",
            "    return p.x;\n",
            "}\n",
        );
        let result = def_at(source, 2, 13).await.expect("p.x field access");
        assert_range(&result, 0, 15, 16);
    });
}

#[test]
fn generic_struct_field_access_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Boxed<T> { value: T }\n",
            "fn f(b: Boxed<i32>) -> i32 {\n",
            "    return b.value;\n",
            "}\n",
        );
        let result = def_at(source, 2, 15).await.expect("b.value field access");
        assert_range(&result, 0, 18, 23);
    });
}

#[test]
fn struct_field_in_literal_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Point { x: i32, y: i32 }\n",
            "fn f() -> Point {\n",
            "    return Point { x: 1, y: 2 };\n",
            "}\n",
        );
        let result = def_at(source, 2, 19).await.expect("field x in literal");
        assert_range(&result, 0, 15, 16);
    });
}

#[test]
fn enum_type_reference_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "enum Color { Red, Green, Blue }\n",
            "fn f() -> Color {\n",
            "    return Color::Red;\n",
            "}\n",
        );
        let result = def_at(source, 2, 13).await.expect("Color:: type ref");
        assert_range(&result, 0, 5, 10);
    });
}

#[test]
fn enum_case_reference_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "enum Color { Red, Green, Blue }\n",
            "fn f() -> Color {\n",
            "    return Color::Red;\n",
            "}\n",
        );
        let result = def_at(source, 2, 19).await.expect("Color::Red case ref");
        assert_range(&result, 0, 13, 16);
    });
}

#[test]
fn variant_type_reference_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "variant Maybe<T> { Just(T), Nothing }\n",
            "fn f() -> Maybe<i32> {\n",
            "    return Maybe::Just(1);\n",
            "}\n",
        );
        let result = def_at(source, 2, 13).await.expect("Maybe:: type ref");
        assert_range(&result, 0, 8, 13);
    });
}

#[test]
fn variant_case_in_constructor_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "variant Maybe<T> { Just(T), Nothing }\n",
            "fn f() -> Maybe<i32> {\n",
            "    return Maybe::Just(1);\n",
            "}\n",
        );
        let result = def_at(source, 2, 20).await.expect("Maybe::Just case ref");
        assert_range(&result, 0, 19, 23);
    });
}

#[test]
fn variant_case_in_pattern_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "variant Maybe<T> { Just(T), Nothing }\n",
            "fn f(m: Maybe<i32>) -> i32 {\n",
            "    return match m {\n",
            "        Just(v) => v,\n",
            "        _::Nothing => 0,\n",
            "    };\n",
            "}\n",
        );
        let result = def_at(source, 3, 10).await.expect("Just pattern");
        assert_range(&result, 0, 19, 23);
    });
}

#[test]
fn inferred_case_in_pattern_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "variant Maybe<T> { Just(T), Nothing }\n",
            "fn f(m: Maybe<i32>) -> i32 {\n",
            "    return match m {\n",
            "        Just(v) => v,\n",
            "        _::Nothing => 0,\n",
            "    };\n",
            "}\n",
        );
        let result = def_at(source, 4, 12).await.expect("_::Nothing pattern");
        assert_range(&result, 0, 28, 35);
    });
}

#[test]
fn inferred_case_in_expression_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "enum Color { Red, Green, Blue }\n",
            "fn f() -> Color {\n",
            "    return _::Green;\n",
            "}\n",
        );
        let result = def_at(source, 2, 15).await.expect("_::Green expression");
        assert_range(&result, 0, 18, 23);
    });
}

#[test]
fn flags_type_reference_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "flags Perms { Read, Write, Execute }\n",
            "fn f() -> Perms {\n",
            "    return Perms::Read;\n",
            "}\n",
        );
        let result = def_at(source, 2, 13).await.expect("Perms:: type ref");
        assert_range(&result, 0, 6, 11);
    });
}

#[test]
fn flags_member_reference_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "flags Perms { Read, Write, Execute }\n",
            "fn f() -> Perms {\n",
            "    return Perms::Read;\n",
            "}\n",
        );
        let result = def_at(source, 2, 19).await.expect("Perms::Read member");
        assert_range(&result, 0, 14, 18);
    });
}

#[test]
fn trait_type_in_impl_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "trait Greet {\n",
            "    fn greet(&self) -> i32;\n",
            "}\n",
            "struct Bot { id: i32 }\n",
            "impl Greet for Bot {\n",
            "    fn greet(&self) -> i32 {\n",
            "        return self.id;\n",
            "    }\n",
            "}\n",
        );
        let result = def_at(source, 4, 7).await.expect("Greet in impl header");
        assert_range(&result, 0, 6, 11);
    });
}

#[test]
fn inherent_method_call_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Counter { n: i32 }\n",
            "impl Counter {\n",
            "    fn get(&self) -> i32 {\n",
            "        return self.n;\n",
            "    }\n",
            "}\n",
            "fn use_it(c: Counter) -> i32 {\n",
            "    return c.get();\n",
            "}\n",
        );
        let result = def_at(source, 7, 14).await.expect("c.get() call");
        assert_range(&result, 2, 7, 10);
    });
}

#[test]
fn static_method_call_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Point { x: i32, y: i32 }\n",
            "impl Point {\n",
            "    fn origin() -> Point {\n",
            "        return Point { x: 0, y: 0 };\n",
            "    }\n",
            "}\n",
            "fn f() -> Point {\n",
            "    return Point::origin();\n",
            "}\n",
        );
        let result = def_at(source, 7, 20)
            .await
            .expect("Point::origin static call");
        assert_range(&result, 2, 7, 13);
    });
}

#[test]
fn global_variable_read_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "global PI: f64 = 3.14;\n",
            "fn f() -> f64 {\n",
            "    return PI;\n",
            "}\n",
        );
        let result = def_at(source, 2, 11).await.expect("read of PI");
        assert_range(&result, 0, 7, 9);
    });
}

#[test]
fn global_variable_write_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "global mut counter: i32 = 0;\n",
            "fn inc() {\n",
            "    counter = counter + 1;\n",
            "}\n",
        );
        let result = def_at(source, 2, 5).await.expect("write of counter");
        assert_range(&result, 0, 11, 18);
    });
}

#[test]
fn newtype_reference_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "type Meters = f64;\n",
            "fn f() -> Meters {\n",
            "    return 100.0 as Meters;\n",
            "}\n",
        );
        let result = def_at(source, 1, 12).await.expect("Meters in return type");
        assert_range(&result, 0, 5, 11);
    });
}

#[test]
fn generic_type_parameter_use_definition() {
    futures::executor::block_on(async {
        let source = concat!("fn identity<T>(x: T) -> T {\n", "    return x;\n", "}\n",);
        let result = def_at(source, 0, 18).await.expect("T in param type");
        assert_range(&result, 0, 12, 13);
    });
}

#[test]
fn cross_file_definition_uses_target_modules_codepoint_columns_not_entrys() {
    // Pre-existing bug class fixed by this commit: `find_definition`
    // passed `Some(source)` (the entry document's text) to
    // `span_to_range` for cross-file def spans, re-encoding the target
    // module's codepoint column against the WRONG source line. Under
    // UTF-16, a 🦀-laden entry line of the same line number would
    // inflate the def's `character` by `len_utf16 - 1` per emoji.
    //
    // Here `helper` lives at codepoint column 7..13 on line 0 of
    // lib.wado (the `pub fn `'s name span). The entry document's line 0
    // is `// 🦀🦀🦀🦀🦀` — 13 codepoints, 18 UTF-16 units. The
    // correctly-encoded range start under UTF-16 must be 7 (lib's
    // line) — not 13 (saturated entry length) and not anything in
    // between.
    futures::executor::block_on(async {
        let lib = "pub fn helper() -> i32 { return 1; }\n";
        let entry = concat!(
            "// 🦀🦀🦀🦀🦀\n",
            "use { helper } from \"./lib.wado\";\n",
            "fn main() -> i32 { return helper(); }\n",
        );
        let result = def_at_in(
            &[("./lib.wado", lib), ("/test.wado", entry)],
            "/test.wado",
            2,
            26, // cursor on `helper` call (ASCII line, byte=codepoint)
        )
        .await
        .expect("cross-file definition");
        assert_eq!(result.uri, "file:///lib.wado");
        // Codepoint columns 7..13 in lib.wado — under any encoding
        // this is the value emitted when we DON'T re-encode against
        // the entry's source.
        assert_range(&result, 0, 7, 13);
    });
}

#[test]
fn imported_item_use_definition() {
    futures::executor::block_on(async {
        let lib = "pub fn helper() -> i32 { return 42; }\n";
        let entry = concat!(
            "use { helper } from \"./lib.wado\";\n",
            "fn main() -> i32 {\n",
            "    return helper();\n",
            "}\n",
        );
        let result = def_at_in(
            &[("./lib.wado", lib), ("/test.wado", entry)],
            "/test.wado",
            2,
            14,
        )
        .await
        .expect("call of imported helper");
        assert_eq!(result.uri, "file:///lib.wado");
        assert_range(&result, 0, 7, 13);
    });
}

#[test]
fn self_in_an_impl_for_a_reference_is_the_pointee_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Point {}\n",
            "trait Make { fn make() -> Self; }\n",
            "impl Make for &Point {\n",
            "    fn make() -> Self { return &Point {}; }\n",
            "}\n",
        );
        let result = def_at(source, 3, 18).await.expect("cursor on `Self`");
        assert_range(&result, 0, 7, 12);
    });
}

#[test]
fn namespaced_type_and_bound_definitions() {
    futures::executor::block_on(async {
        let lib = "pub struct Point {}\npub trait Show {}\n";
        let entry = concat!(
            "use geo from \"./lib.wado\";\n",
            "fn f<T: geo::Show>(p: geo::Point, t: T) {}\n",
        );
        let files = [("./lib.wado", lib), ("/test.wado", entry)];
        let point = def_at_in(&files, "/test.wado", 1, 28)
            .await
            .expect("cursor on `Point` after `geo::`");
        assert_eq!(point.uri, "file:///lib.wado");
        assert_range(&point, 0, 11, 16);
        let show = def_at_in(&files, "/test.wado", 1, 13)
            .await
            .expect("cursor on `Show` after `geo::`");
        assert_eq!(show.uri, "file:///lib.wado");
        assert_range(&show, 1, 10, 14);
    });
}

#[test]
fn use_specifier_definition() {
    futures::executor::block_on(async {
        let lib = "pub fn helper() -> i32 { return 42; }\n";
        let entry = concat!(
            "use { helper } from \"./lib.wado\";\n",
            "fn main() -> i32 {\n",
            "    return helper();\n",
            "}\n",
        );
        let result = def_at_in(
            &[("./lib.wado", lib), ("/test.wado", entry)],
            "/test.wado",
            0,
            9,
        )
        .await
        .expect("cursor on `helper` inside use{}");
        assert_eq!(result.uri, "file:///lib.wado");
        assert_range(&result, 0, 7, 13);
    });
}

#[test]
fn aliased_import_use_definition() {
    futures::executor::block_on(async {
        let lib = "pub fn helper() -> i32 { return 42; }\n";
        let entry = concat!(
            "use { helper as h } from \"./lib.wado\";\n",
            "fn main() -> i32 {\n",
            "    return h();\n",
            "}\n",
        );
        let result = def_at_in(
            &[("./lib.wado", lib), ("/test.wado", entry)],
            "/test.wado",
            2,
            11,
        )
        .await
        .expect("call of aliased h()");
        assert_eq!(result.uri, "file:///lib.wado");
        assert_range(&result, 0, 7, 13);
    });
}

#[test]
fn interface_member_use_specifier_definition() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub interface Greeting {\n",
            "    fn hello() -> String;\n",
            "}\n",
        );
        let entry = concat!(
            "use { Greeting::{hello as hi} } from \"./lib.wado\";\n",
            "fn main() -> String with Greeting {\n",
            "    return hi();\n",
            "}\n",
        );
        let files = [("./lib.wado", lib), ("/test.wado", entry)];
        let interface = def_at_in(&files, "/test.wado", 0, 8)
            .await
            .expect("cursor on `Greeting` inside use{}");
        assert_eq!(interface.uri, "file:///lib.wado");
        assert_range(&interface, 0, 14, 22);
        let member = def_at_in(&files, "/test.wado", 0, 18)
            .await
            .expect("cursor on `hello` inside Greeting::{}");
        assert_eq!(member.uri, "file:///lib.wado");
        assert_range(&member, 1, 7, 12);
    });
}

#[test]
fn effect_in_with_clause_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "interface Log {\n",
            "    fn write(&self, msg: String);\n",
            "}\n",
            "fn run() with Log {\n",
            "}\n",
        );
        let result = def_at(source, 3, 15).await.expect("Log in with clause");
        assert_range(&result, 0, 10, 13);
    });
}

#[test]
fn generic_effect_parameter_use_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn wrapper<effect E>(f: fn() with E) with E {\n",
            "    f();\n",
            "}\n",
        );
        let result = def_at(source, 0, 34).await.expect("E in inner with clause");
        assert_range(&result, 0, 18, 19);
    });
}

#[test]
fn include_str_path_definition() {
    futures::executor::block_on(async {
        let runtime = "// helper\n";
        let entry = concat!(
            "fn f() {\n",
            "    let x = #include_str(\"./runtime.wado\");\n",
            "}\n",
        );
        let result = def_at_in(
            &[("/runtime.wado", runtime), ("/test.wado", entry)],
            "/test.wado",
            1,
            30,
        )
        .await
        .expect("cursor inside #include_str path");
        assert_eq!(result.uri, "file:///runtime.wado");
        assert_eq!(result.range.start.line, 0);
        assert_eq!(result.range.start.character, 0);
    });
}

// The cursor on the `#include_str` macro name (not the path literal) currently
// falls into `file_path_definition` because `Literal::IncludeStr` carries no
// span of the path's own and the matcher keys off the entire literal span. This test
// pins the behaviour so narrowing the match to the path literal is a
// deliberate change.
#[test]
fn include_str_macro_name_currently_jumps_to_file() {
    futures::executor::block_on(async {
        let runtime = "// helper\n";
        let entry = concat!(
            "fn f() {\n",
            "    let x = #include_str(\"./runtime.wado\");\n",
            "}\n",
        );
        // Cursor on the `#` of `#include_str` (column 13, 1-based).
        let result = def_at_in(
            &[("/runtime.wado", runtime), ("/test.wado", entry)],
            "/test.wado",
            1,
            12,
        )
        .await
        .expect("cursor on `#include_str` macro name");
        assert_eq!(result.uri, "file:///runtime.wado");
    });
}

#[test]
fn include_bytes_path_definition() {
    futures::executor::block_on(async {
        let icon = "fake-bytes\n";
        let entry = concat!(
            "fn f() {\n",
            "    let x = #include_bytes(\"./icon.png\");\n",
            "}\n",
        );
        let result = def_at_in(
            &[("/icon.png", icon), ("/test.wado", entry)],
            "/test.wado",
            1,
            32,
        )
        .await
        .expect("cursor inside #include_bytes path");
        assert_eq!(result.uri, "file:///icon.png");
        assert_eq!(result.range.start.line, 0);
        assert_eq!(result.range.start.character, 0);
    });
}

#[test]
fn global_closure_call_callee_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "global ADD100: fn(i32) -> i32 = |z: i32| z + 100;\n",
            "fn run() -> i32 {\n",
            "    return ADD100(5);\n",
            "}\n",
        );
        let result = def_at(source, 2, 13)
            .await
            .expect("call callee ADD100 resolves to the global");
        assert_range(&result, 0, 7, 13);
    });
}

#[test]
fn local_closure_call_callee_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn f() -> i32 {\n",
            "    let g = |z: i32| z + 1;\n",
            "    return g(5);\n",
            "}\n",
        );
        let result = def_at(source, 2, 11)
            .await
            .expect("call callee g resolves to the local");
        assert_range(&result, 1, 8, 9);
    });
}

#[test]
fn use_from_filename_definition() {
    futures::executor::block_on(async {
        let lib = "pub fn helper() -> i32 { return 42; }\n";
        let entry = concat!(
            "use { helper } from \"./lib.wado\";\n",
            "fn main() -> i32 {\n",
            "    return helper();\n",
            "}\n",
        );
        let result = def_at_in(
            &[("./lib.wado", lib), ("/test.wado", entry)],
            "/test.wado",
            0,
            25,
        )
        .await
        .expect("cursor inside \"./lib.wado\" string");
        assert_eq!(result.uri, "file:///lib.wado");
        assert_eq!(result.range.start.line, 0);
        assert_eq!(result.range.start.character, 0);
    });
}

#[test]
fn namespace_import_name_definition() {
    futures::executor::block_on(async {
        let lib = "pub fn helper() -> i32 { return 42; }\n";
        let entry = concat!(
            "use lib from \"./lib.wado\";\n",
            "fn main() -> i32 {\n",
            "    return lib::helper();\n",
            "}\n",
        );
        let result = def_at_in(
            &[("./lib.wado", lib), ("/test.wado", entry)],
            "/test.wado",
            0,
            5,
        )
        .await
        .expect("cursor on the namespace name");
        assert_eq!(result.uri, "file:///lib.wado");
        assert_eq!(result.range.start.line, 0);
        assert_eq!(result.range.start.character, 0);
    });
}

#[test]
fn namespaced_bound_trait_definition() {
    futures::executor::block_on(async {
        let lib = "pub trait Show {\n    fn show(&self) -> i32;\n}\n";
        let entry = concat!(
            "use geo from \"./lib.wado\";\n",
            "fn shown<T: geo::Show>(t: &T) -> i32 with _ {\n",
            "    return t.show();\n",
            "}\n",
        );
        let result = def_at_in(
            &[("./lib.wado", lib), ("/test.wado", entry)],
            "/test.wado",
            1,
            18,
        )
        .await
        .expect("cursor on the trait name");
        assert_eq!(result.uri, "file:///lib.wado");
        assert_eq!(result.range.start.line, 0);
    });
}

#[test]
fn bound_trait_definition() {
    futures::executor::block_on(async {
        let lib = "pub trait Show {\n    fn show(&self) -> i32;\n}\n";
        let entry = concat!(
            "use { Show } from \"./lib.wado\";\n",
            "fn shown<T: Show>(t: &T) -> i32 with _ {\n",
            "    return t.show();\n",
            "}\n",
        );
        let result = def_at_in(
            &[("./lib.wado", lib), ("/test.wado", entry)],
            "/test.wado",
            1,
            13,
        )
        .await
        .expect("cursor on the trait name");
        assert_eq!(result.uri, "file:///lib.wado");
    });
}

#[test]
fn trait_qualified_call_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Node { v: i32 }\n",
            "trait Marker {\n",
            "    fn tag(&self) -> i32;\n",
            "}\n",
            "trait Signal {\n",
            "    fn tag(&self) -> i32;\n",
            "}\n",
            "impl Marker for Node {\n",
            "    fn tag(&self) -> i32 {\n",
            "        return self.v;\n",
            "    }\n",
            "}\n",
            "impl Signal for Node {\n",
            "    fn tag(&self) -> i32 {\n",
            "        return self.v * 100;\n",
            "    }\n",
            "}\n",
            "fn f(n: Node) -> i32 {\n",
            "    return Marker::tag(&n) + Signal::tag(&n);\n",
            "}\n",
        );
        // Both impls target `Node` and declare `tag`, so only the trait the
        // call names distinguishes them: each edge must land on the impl
        // dispatch selected, not on whichever block comes first.
        let marker = def_at(source, 18, 20).await.expect("Marker::tag call");
        assert_range(&marker, 8, 7, 10);
        let signal = def_at(source, 18, 39).await.expect("Signal::tag call");
        assert_range(&signal, 13, 7, 10);
    });
}

#[test]
fn conversion_overload_definition_follows_the_argument() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Wrapper { v: i32 }\n",
            "impl From<i32> for Wrapper {\n",
            "    fn from(x: i32) -> Wrapper {\n",
            "        return Wrapper { v: x };\n",
            "    }\n",
            "}\n",
            "impl From<bool> for Wrapper {\n",
            "    fn from(b: bool) -> Wrapper {\n",
            "        return Wrapper { v: 0 };\n",
            "    }\n",
            "}\n",
            "fn f() -> i32 {\n",
            "    let a = Wrapper::from(true);\n",
            "    let b = Wrapper::from(7);\n",
            "    return a.v + b.v;\n",
            "}\n",
        );
        // Both impls declare `from` on `Wrapper`; only the argument's type
        // says which one a call resolves to.
        let from_bool = def_at(source, 12, 22).await.expect("Wrapper::from(true)");
        assert_range(&from_bool, 7, 7, 11);
        let from_i32 = def_at(source, 13, 22).await.expect("Wrapper::from(7)");
        assert_range(&from_i32, 2, 7, 11);
    });
}

#[test]
fn waiting_call_definition_follows_the_settled_receiver() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Bx<T> { v: T }\n",
            "fn mk<T: Default>() -> Bx<T> { return Bx { v: T::default() }; }\n",
            "trait Me with () { fn me(&self) -> i32; }\n",
            "impl Me for Bx<u64> {\n",
            "    fn me(&self) -> i32 { return 1; }\n",
            "}\n",
            "impl Me for Bx<i64> {\n",
            "    fn me(&self) -> i32 { return 2; }\n",
            "}\n",
            "fn f() -> i32 {\n",
            "    let b = mk();\n",
            "    let r = b.me();\n",
            "    let _d: Bx<i64> = b;\n",
            "    return r;\n",
            "}\n",
        );
        // The call waits for `b` to settle, so only the later line says which
        // impl's `me` it reaches.
        let me = def_at(source, 11, 14).await.expect("b.me()");
        assert_range(&me, 7, 7, 9);
    });
}

#[test]
fn waiting_static_call_definition_follows_the_settled_instance() {
    futures::executor::block_on(async {
        let source = concat!(
            "struct Bx<T> { v: Option<T> }\n",
            "trait Mk with () { fn make(x: i32) -> Self; }\n",
            "impl Mk for Bx<i32> {\n",
            "    fn make(x: i32) -> Self { return Bx { v: Some(x) }; }\n",
            "}\n",
            "impl Mk for Bx<bool> {\n",
            "    fn make(x: i32) -> Self { return Bx { v: Some(x > 0) }; }\n",
            "}\n",
            "fn f() {\n",
            "    let b = Bx::make(1);\n",
            "    let _d: Bx<bool> = b;\n",
            "}\n",
        );
        let make = def_at(source, 9, 17).await.expect("Bx::make(1)");
        assert_range(&make, 6, 7, 11);
    });
}

#[test]
fn namespaced_static_call_definition() {
    futures::executor::block_on(async {
        let helper = concat!(
            "pub struct Pair { pub x: i32 }\n",
            "impl Pair {\n",
            "    pub fn make() -> Pair {\n",
            "        return Pair { x: 1 };\n",
            "    }\n",
            "}\n",
        );
        // `ns::Type::method` is three segments, so the namespace prefix is
        // never stripped and the bare `Type::method` branch — the one that
        // records the edge — is not reached.
        let entry = concat!(
            "use helper from \"./helper.wado\";\n",
            "fn f() -> i32 {\n",
            "    let p = helper::Pair::make();\n",
            "    return p.x;\n",
            "}\n",
        );
        let result = def_at_in(
            &[("./helper.wado", helper), ("/test.wado", entry)],
            "/test.wado",
            2,
            27,
        )
        .await
        .expect("helper::Pair::make");
        assert_eq!(result.uri, "file:///helper.wado");
        assert_range(&result, 2, 11, 15);
    });
}

#[test]
fn namespaced_static_call_owner_definition() {
    futures::executor::block_on(async {
        let helper = concat!(
            "pub struct Pair { pub x: i32 }\n",
            "impl Pair {\n",
            "    pub fn make() -> Pair {\n",
            "        return Pair { x: 1 };\n",
            "    }\n",
            "}\n",
            "pub flags Perms { Read, Write }\n",
        );
        let entry = concat!(
            "use helper from \"./helper.wado\";\n",
            "fn f() -> u32 {\n",
            "    let p = helper::Pair::make();\n",
            "    return helper::Perms::all() as u32;\n",
            "}\n",
        );
        let files = [("./helper.wado", helper), ("/test.wado", entry)];
        let pair = def_at_in(&files, "/test.wado", 2, 21)
            .await
            .expect("the `Pair` of helper::Pair::make");
        assert_eq!(pair.uri, "file:///helper.wado");
        assert_range(&pair, 0, 11, 15);
        let perms = def_at_in(&files, "/test.wado", 3, 20)
            .await
            .expect("the `Perms` of helper::Perms::all");
        assert_eq!(perms.uri, "file:///helper.wado");
        assert_range(&perms, 6, 10, 15);
    });
}

#[test]
fn alias_static_method_call_definition() {
    futures::executor::block_on(async {
        // `Alias::make` resolves through the alias to `Pair`, which declares
        // the method; the alias declares none.
        let source = concat!(
            "struct Pair { x: i32 }\n",
            "impl Pair {\n",
            "    fn make() -> Pair {\n",
            "        return Pair { x: 1 };\n",
            "    }\n",
            "}\n",
            "type Alias = Pair;\n",
            "fn f() -> Pair {\n",
            "    return Alias::make();\n",
            "}\n",
        );
        let result = def_at(source, 8, 19).await.expect("Alias::make");
        assert_range(&result, 2, 7, 11);
    });
}

#[test]
fn chained_alias_static_method_call_definition() {
    futures::executor::block_on(async {
        // Each alias in the chain declares nothing, so resolution peels all of
        // them rather than stopping at the first link.
        let source = concat!(
            "struct Pair { x: i32 }\n",
            "impl Pair {\n",
            "    fn make() -> Pair {\n",
            "        return Pair { x: 1 };\n",
            "    }\n",
            "}\n",
            "type Mid = Pair;\n",
            "type Outer = Mid;\n",
            "fn f() -> Pair {\n",
            "    return Outer::make();\n",
            "}\n",
        );
        let result = def_at(source, 9, 19).await.expect("Outer::make");
        assert_range(&result, 2, 7, 11);
    });
}

#[test]
fn index_mut_method_call_definition() {
    futures::executor::block_on(async {
        // `w[0].add(..)` on a `&mut self` method routes through `IndexMut`,
        // a path of its own that must record the method name's edge itself.
        let source = concat!(
            "struct Acc { sum: i32 }\n",
            "impl Acc {\n",
            "    fn add(&mut self, n: i32) {\n",
            "        self.sum = self.sum + n;\n",
            "    }\n",
            "}\n",
            "struct Wrapper { acc: Acc }\n",
            "impl Index<i32> for Wrapper {\n",
            "    type Output = Acc;\n",
            "    fn index(&self, _idx: i32) -> &Self::Output { yield &self.acc; }\n",
            "}\n",
            "impl IndexMut<i32> for Wrapper {\n",
            "    fn index_mut(&mut self, _idx: i32) -> &mut Self::Output {\n",
            "        yield &mut self.acc;\n",
            "    }\n",
            "}\n",
            "fn f(w: &mut Wrapper) {\n",
            "    w[0].add(1);\n",
            "}\n",
        );
        let result = def_at(source, 17, 10).await.expect("w[0].add");
        assert_range(&result, 2, 7, 10);
    });
}

#[test]
fn self_definition() {
    futures::executor::block_on(async {
        // `Self` stands for the impl's type wherever it is written: a type,
        // a case path, a struct literal, a static call.
        let source = concat!(
            "variant Mb { J(i32), N }\n",
            "impl Mb {\n",
            "    fn mk(v: i32) -> Mb {\n",
            "        let x: Self = Self::J(v);\n",
            "        return x;\n",
            "    }\n",
            "    fn none() -> Mb { return Self::N; }\n",
            "}\n",
            "struct P { x: i32 }\n",
            "impl P {\n",
            "    fn make() -> P { return Self { x: 1 }; }\n",
            "    fn again() -> P { return Self::make(); }\n",
            "}\n",
        );
        for (line, character) in [(3, 15), (3, 22), (6, 29)] {
            let result = def_at(source, line, character)
                .await
                .expect("Self in impl Mb");
            assert_range(&result, 0, 8, 10);
        }
        for (line, character) in [(10, 28), (11, 29)] {
            let result = def_at(source, line, character)
                .await
                .expect("Self in impl P");
            assert_range(&result, 8, 7, 8);
        }
    });
}

#[test]
fn trait_contract_clause_definition() {
    futures::executor::block_on(async {
        let source = concat!(
            "fn small(n: i32) -> bool { return n < 10; }\n",
            "trait Get with () {\n",
            "    fn get(&self, i: i32) -> i32\n",
            "        contract small(i);\n",
            "}\n",
        );
        let param = def_at(source, 3, 23).await.expect("i in a trait clause");
        assert_range(&param, 2, 18, 19);
        let callee = def_at(source, 3, 18)
            .await
            .expect("small in a trait clause");
        assert_range(&callee, 0, 3, 8);
    });
}
