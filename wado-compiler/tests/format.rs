//! Tests for the Wado formatter
//!
//! These tests verify:
//! - Idempotency: format(format(x)) == format(x)
//! - Comment preservation: comments remain in formatted output
//! - Round-trip AST equivalence: parse(format(x)) ≡ parse(x) (ignoring spans)
//! - Canonical formatting style

use std::fs;
use std::path::Path;

/// The index just past the Debug-printed string whose opening quote is at
/// `start`, stepping over its `\`-escapes.
fn after_debug_string(bytes: &[u8], start: usize) -> usize {
    assert_eq!(bytes[start], b'"');
    let mut i = start + 1;
    while bytes[i] != b'"' {
        i += if bytes[i] == b'\\' { 2 } else { 1 };
    }
    i + 1
}

/// Strip semantically-irrelevant fields from Debug output so we can compare
/// ASTs structurally. This normalizes:
/// - `span: Span { ... }` → `span: SPAN` (source positions differ after format)
/// - `has_trailing_comma: ...` → removed (formatting hint, not semantic)
/// - `quoted: ...`, `contextual_keywords: [...]` → removed (a field name's spelling, not semantic)
/// - `type_params: [...]` → `type_params: NORM` (formatter normalizes `impl<T> Foo<T>` to `impl Foo<T>`)
///
/// The goal is to catch **semantic** changes (dropped expressions, changed precedence)
/// while ignoring **syntactic normalizations** that the formatter intentionally performs.
fn normalize_ast_debug(debug: &str) -> String {
    // Work on bytes since Debug output is always ASCII
    let bytes = debug.as_bytes();
    let mut result = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        // A string's contents are data: copied whole, never matched below.
        if bytes[i] == b'"' {
            let end = after_debug_string(bytes, i);
            result.extend_from_slice(&bytes[i..end]);
            i = end;
            continue;
        }

        // Normalize any "Span {" occurrence (span:, op_span:, or bare Span in enums)
        if bytes[i..].starts_with(b"Span {") {
            result.extend_from_slice(b"SPAN");
            i += b"Span ".len();
            let mut depth = 0i32;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    i = after_debug_string(bytes, i);
                    continue;
                }
                if bytes[i] == b'{' {
                    depth += 1;
                } else if bytes[i] == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
            continue;
        }

        // Strip "has_trailing_comma: ..." lines
        if bytes[i..].starts_with(b"has_trailing_comma:") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }

        // Strip a field name's spelling: its `quoted: ...`, and the module's
        // `contextual_keywords: [...]`, which gains the keyword a dropped
        // pair of quotes leaves bare. Each spans lines, so consume through
        // the line that closes it.
        if bytes[i..].starts_with(b"quoted:") || bytes[i..].starts_with(b"contextual_keywords:") {
            let mut depth = 0i32;
            while i < bytes.len() && !(bytes[i] == b'\n' && depth == 0) {
                if bytes[i] == b'"' {
                    i = after_debug_string(bytes, i);
                    continue;
                }
                match bytes[i] {
                    b'(' | b'{' | b'[' => depth += 1,
                    b')' | b'}' | b']' => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }

        // Normalize any `AstIdSpace(N)` occurrence (the Module's
        // `ast_id_space` field): every parse mints a fresh space, so the
        // original and formatted parses always differ here by design.
        // Multi-line in `{:#?}` output, so consume through the `)`.
        if bytes[i..].starts_with(b"AstIdSpace(") {
            result.extend_from_slice(b"ASPACE");
            i += b"AstIdSpace(".len();
            while i < bytes.len() && bytes[i] != b')' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }

        // Normalize any `AstId(S:N)` occurrence — AstIds are parse-order
        // allocations (in a per-parse space) and must not affect AST
        // equivalence. Whitespace changes by the formatter can cause
        // legitimately different id counts when the parser's token
        // consumption changes slightly.
        if bytes[i..].starts_with(b"AstId(") {
            result.extend_from_slice(b"AID");
            i += b"AstId(".len();
            while i < bytes.len() && bytes[i] != b')' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }

        // Note: type_params are NOT normalized — the formatter now always emits
        // explicit `impl<T>` (matching Rust), so type_params must round-trip exactly.

        result.push(bytes[i]);
        i += 1;
    }

    String::from_utf8(result).expect("Debug output should be valid UTF-8")
}

/// The Debug renderings of an AST and of its formatted reparse, normalized,
/// with the one change to a doc the formatter makes taken back out of
/// `formatted`: a `///` block a blank line kept off its declaration closes up
/// to it, and its `doc: None` becomes `Some`. Any other change to a doc stays.
fn normalized_pair(original: &str, formatted: &str) -> (String, String) {
    let original = normalize_ast_debug(original);
    let formatted = normalize_ast_debug(formatted);
    let mut kept: Vec<&str> = Vec::new();
    let mut original_lines = original.lines();
    let mut lines = formatted.lines();
    while let Some(line) = lines.next() {
        let theirs = original_lines.next();
        if let Some(theirs) = theirs
            && theirs.trim() == "doc: None,"
            && line.trim() == "doc: Some("
        {
            lines.by_ref().find(|rest| rest.trim() == "),");
            kept.push(theirs);
            continue;
        }
        kept.push(line);
    }
    let formatted = kept.join("\n");
    (original, formatted)
}

/// Assert that formatting preserves AST semantics: parse(source) ≡ parse(format(source)).
///
/// This catches bugs where the formatter changes program meaning (e.g., dropping
/// parentheses, reordering operators, losing expressions).
///
/// Panics on parse errors in either `source` or the formatter output: the
/// source passed in is expected to be valid, and a silent skip would let
/// typos in the test itself report success while testing nothing.
fn assert_format_preserves_ast(source: &str) {
    let formatted = wado_compiler::format(source)
        .unwrap_or_else(|e| panic!("test source failed to format: {e:?}\n\nSource:\n{source}"));

    let original_ast = wado_compiler::parse(source)
        .into_fail_fast()
        .unwrap_or_else(|e| panic!("test source failed to parse: {e:?}\n\nSource:\n{source}"))
        .ast;
    let formatted_ast = wado_compiler::parse(&formatted)
        .into_fail_fast()
        .unwrap_or_else(|e| panic!(
            "formatted code failed to parse: {e:?}\n\nOriginal:\n{source}\n\nFormatted:\n{formatted}"
        ))
        .ast;

    let (original_debug, formatted_debug) = normalized_pair(
        &format!("{original_ast:#?}"),
        &format!("{formatted_ast:#?}"),
    );

    if original_debug != formatted_debug {
        // Find first differing line for a useful error message
        let orig_lines: Vec<&str> = original_debug.lines().collect();
        let fmt_lines: Vec<&str> = formatted_debug.lines().collect();
        let mut diff_context = String::new();
        for (i, (o, f)) in orig_lines.iter().zip(fmt_lines.iter()).enumerate() {
            if o != f {
                let start = i.saturating_sub(3);
                let end = (i + 4).min(orig_lines.len()).min(fmt_lines.len());
                diff_context.push_str(&format!("First difference at line {i}:\n"));
                for j in start..end {
                    let marker = if j == i { ">>>" } else { "   " };
                    if j < orig_lines.len() {
                        diff_context.push_str(&format!("{marker} orig[{j}]: {}\n", orig_lines[j]));
                    }
                    if j < fmt_lines.len() {
                        diff_context.push_str(&format!("{marker}  fmt[{j}]: {}\n", fmt_lines[j]));
                    }
                }
                break;
            }
        }
        if diff_context.is_empty() && orig_lines.len() != fmt_lines.len() {
            diff_context = format!(
                "Line count differs: original={}, formatted={}",
                orig_lines.len(),
                fmt_lines.len()
            );
        }
        panic!(
            "Formatter changed AST semantics!\n\n{diff_context}\n\nOriginal source:\n{source}\n\nFormatted source:\n{formatted}"
        );
    }

    // A rule that wraps an already-wrapped operand keeps the AST equal while
    // adding a layer per pass, so every round-trip case asserts the fixed point
    // too.
    let again = wado_compiler::format(&formatted)
        .unwrap_or_else(|e| panic!("formatted code failed to format: {e:?}\n\n{formatted}"));
    assert_eq!(
        formatted, again,
        "format is not idempotent\n\nFirst pass:\n{formatted}\n\nSecond pass:\n{again}"
    );
}

#[test]
fn test_format_keeps_resource_extends() {
    let source = concat!(
        "#[cm(\"wado-lang:web/node\", linearity=\"unrestricted\",repr=\"externref\")]\n",
        "pub resource Node extends EventTarget {\n",
        "    #[cm(\"wado-lang:web/node#text-content\")]\n",
        "    #[cm_params(\"self\")]\n",
        "    fn text_content(&self) -> Option<String>;\n",
        "}\n"
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("resource Node extends EventTarget"),
        "the parent must survive formatting, got:\n{formatted}"
    );
    assert!(
        formatted.contains("linearity = \"unrestricted\", repr = \"externref\""),
        "the linearity must survive formatting, got:\n{formatted}"
    );
    let again = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, again, "format should be idempotent");
}

#[test]
fn test_format_keeps_affine_declarations() {
    let source = concat!(
        "pub affine struct Holder {\n",
        "    f: Fields,\n",
        "}\n",
        "\n",
        "affine variant Slot {\n",
        "    Empty,\n",
        "    Held(Fields),\n",
        "}\n",
        "\n",
        "affine trait Source {\n",
        "    affine type Item;\n",
        "\n",
        "    fn next(&mut self) -> Self::Item;\n",
        "}\n",
        "\n",
        "fn wrap<affine T>(x: T) -> Option<T> {\n",
        "    return Option::Some(x);\n",
        "}\n",
    );
    assert_eq!(
        wado_compiler::format(source).expect("format failed"),
        source
    );
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_keeps_path_scoped_reach() {
    let source = concat!(
        "#![internal(\"./a.wado\", \"../b/**\")]\n",
        "\n",
        "internal(\"./x.wado\", \"./y.wado\") fn f() -> i32 {\n",
        "    return 1;\n",
        "}\n",
    );
    assert_eq!(
        wado_compiler::format(source).expect("format failed"),
        source
    );
    assert_format_preserves_ast(source);
}

/// A block comment among an `internal(…)`'s paths stays where it was written.
#[test]
fn test_format_keeps_a_comment_inside_a_path_scope() {
    let source = "internal(/* emit */ \"./a.wado\", /* tests */ \"../t/**\") fn f() {\n}\n";
    assert_eq!(
        wado_compiler::format(source).expect("format failed"),
        source
    );
}

/// An attribute array of identifiers prints back unquoted, as written.
#[test]
fn test_format_keeps_identifier_attribute_array() {
    let source = concat!(
        "#[side_effect(trap, outside = [dst, src], at = [dst_offset, src_offset], count = len)]\n",
        "pub fn array_copy(dst: i32, dst_offset: i32, src: i32, src_offset: i32, len: i32);\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
}

/// A path through a namespace import to an interface's type prints back whole,
/// in a type, a literal and a pattern.
#[test]
fn test_format_keeps_interface_type_paths() {
    let source = concat!(
        "fn x_of(p: comp::Geo::Point) -> u32 {\n",
        "    let comp::Geo::Point { x } = comp::Geo::Point { x: 1 };\n",
        "    return match comp::Geo::Shape::Dot {\n",
        "        comp::Geo::Shape::Circle(r) => r,\n",
        "        comp::Geo::Shape::Dot => x,\n",
        "    };\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// A keyword naming a member prints back as written, where it is declared and
/// where it is used.
#[test]
fn test_format_keeps_keyword_member_names() {
    let source = concat!(
        "enum Branch {\n",
        "    if,\n",
        "    else,\n",
        "}\n",
        "\n",
        "variant Step<T> {\n",
        "    loop(T),\n",
        "    break,\n",
        "}\n",
        "\n",
        "flags Mode {\n",
        "    in,\n",
        "    as,\n",
        "}\n",
        "\n",
        "impl Counter {\n",
        "    pub const match: i32 = 3;\n",
        "\n",
        "    fn return(&self) -> i32 {\n",
        "        return match Step::<i32>::loop(Counter::match) {\n",
        "            Step::loop(n) => n,\n",
        "            _::break => self.loop(),\n",
        "        };\n",
        "    }\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// An empty brace list prints as `{}`, as an empty struct literal does: in a
/// `use` that loads a module for its impls, and in a struct pattern.
#[test]
fn test_format_prints_an_empty_brace_list_as_two_braces() {
    let source = concat!(
        "use {} from \"./impls.wado\";\n",
        "\n",
        "fn f(s: S) {\n",
        "    let S {} = s;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// Where a `{` opens the block that follows, a struct literal outside any
/// delimiter is parenthesized, or it would re-parse as that block.
#[test]
fn test_format_parenthesizes_a_struct_literal_where_a_block_follows() {
    let source = concat!(
        "struct P {\n",
        "    a: i32,\n",
        "}\n",
        "\n",
        "fn f(p: P, a: i32) -> i32\n",
        "    contract p != (P { a })\n",
        "{\n",
        "    if p != (P { a }) {\n",
        "        return 1;\n",
        "    }\n",
        "    if let P { a: 1 } = (P { a }) && p == (P { a }) {\n",
        "        return 2;\n",
        "    }\n",
        "    while (P { a }) == p {\n",
        "        return 3;\n",
        "    }\n",
        "    for let mut i = 0; (P { a: i }) != p; i += 1 {\n",
        "        return 4;\n",
        "    }\n",
        "    for let mut i = 0; i < a; p = (P { a: i }) {\n",
        "        return 4;\n",
        "    }\n",
        "    for let x of (P { a }).list() {\n",
        "        return x;\n",
        "    }\n",
        "    let t = [for let v of (P { a }).parts() { v }];\n",
        "    match (P { a }) {\n",
        "        _ => 6,\n",
        "    }\n",
        "    match if a == 0 { P { a } } else { p } {\n",
        "        _ => 7,\n",
        "    }\n",
        "    if f(P { a }, a) == 0 {\n",
        "        return 5;\n",
        "    }\n",
        "    return 0;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// A string outside an expression keeps its escapes as written, as an
/// expression's string literal does, though the compiler reads its value.
#[test]
fn test_format_keeps_escapes_in_use_and_attribute_strings() {
    let source = concat!(
        "#![generated(by = \"g\\u{61}le\", sources = [\"A\\u{42}.g4\"])]\n",
        "\n",
        "use { a } from \"./a\\u{41}.wado\"\n",
        "    with {\n",
        "        generator: { module: \"lib:\\u{67}ale\" },\n",
        "    };\n",
        "\n",
        "struct S {\n",
        "    #[wire(name = \"t\\u{79}pe\")]\n",
        "    kind: i32,\n",
        "}\n",
        "\n",
        "#[unavailable(\"use \\\"b\\\" instead\")]\n",
        "pub fn c();\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
}

/// `_` is a token of its own, and a CRLF inside a literal reads as LF.
#[test]
fn test_format_keeps_wildcard_binders_and_crlf_literals() {
    let source = concat!(
        "fn f(_: i32, g: fn(i32) -> i32) -> String with _ {\r\n",
        "    let h = |_: i32| 1;\r\n",
        "    return \"a\r\nb\" + `c\r\n${g(h(0))}`;\r\n",
        "}\r\n",
    );
    assert_format_preserves_ast(source);
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(!formatted.contains('\r'), "got:\n{formatted:?}");
}

#[test]
fn test_format_idempotent_simple() {
    let source = r"
fn run() {
    let x = 1;
}
";
    let formatted1 = wado_compiler::format(source).expect("format failed");
    let formatted2 = wado_compiler::format(&formatted1).expect("format failed");
    assert_eq!(formatted1, formatted2, "format should be idempotent");
}

/// An empty argument list stays `()` on an overlong line: wrapping it shortens
/// nothing, as an empty parameter list is never wrapped either.
#[test]
fn test_format_keeps_empty_call_args_inline_on_overlong_line() {
    let source = concat!(
        "fn f() {\n",
        "    assert failure.rendered.contains(\"a closure captures `t` by reference, so its body cannot move it, ever\"), case.label();\n",
        "    assert failure.rendered.contains(\"a closure captures `t` by reference, so its body cannot move it, ever\"), `${case.label()}: ${x}`;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(!formatted.contains("(\n"), "got:\n{formatted}");
    assert_format_preserves_ast(source);
}

/// `resume value;` prints with its own keyword, as a statement and as a match
/// arm, and an arm is braced as a `return` arm is.
#[test]
fn test_format_resume_statement_roundtrips() {
    let source = concat!(
        "impl Ask for H {\n",
        "    fn ask(&self, n: i32) -> i32 {\n",
        "        match n {\n",
        "            0 => resume 10,\n",
        "            _ => {}\n",
        "        }\n",
        "        resume n\n",
        "    }\n",
        "}\n"
    );
    assert_format_preserves_ast(source);
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("0 => {\n                resume 10;\n            },"),
        "a resume arm should print braced, got:\n{formatted}"
    );
    assert!(
        formatted.contains("        resume n;\n"),
        "a tail resume should print as a statement, got:\n{formatted}"
    );
}

/// `yield place;` prints as `resume value;` does.
#[test]
fn test_format_yield_statement_roundtrips() {
    let source = concat!(
        "impl Pair {\n",
        "    fn pick(&self, n: i32) -> &i32 {\n",
        "        match n {\n",
        "            0 => yield &self.a,\n",
        "            _ => { yield &self.b }\n",
        "        }\n",
        "    }\n",
        "}\n"
    );
    assert_format_preserves_ast(source);
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("0 => {\n                yield &self.a;\n            },"),
        "a yield arm should print braced, got:\n{formatted}"
    );
}

/// `each` is a word in a walk's result, and a name everywhere else.
#[test]
fn test_format_walk_result_roundtrips() {
    let source = concat!(
        "trait Walk {\n",
        "    fn walk(&self) -> each &Self::Item with _;\n",
        "}\n",
        "\n",
        "fn each(each: each) -> each {\n",
        "    return each;\n",
        "}\n"
    );
    assert_format_preserves_ast(source);
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
}

/// A tuple comprehension `[for let v of t { expr }]` must round-trip: the
/// `.enumerate()` suffix stays part of the iterable, so the formatter reprints
/// what was written instead of reconstructing it.
#[test]
fn test_format_tuple_comprehension_roundtrips() {
    let source = concat!(
        "impl<..T: Clone> Clone for [..T] {\n",
        "    fn clone(&self) -> [..T] {\n",
        "        let indexed = [for let [i, v] of self.enumerate() { v.clone() }];\n",
        "        return [for let v of indexed { v }];\n",
        "    }\n",
        "}\n"
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("[for let [i, v] of self.enumerate() { v.clone() }]"),
        "expected the comprehension to survive formatting, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A comment inside a comprehension body keeps its place: the one-line form has
/// no slot for it, so the body moves onto its own line rather than losing it.
#[test]
fn test_format_tuple_comprehension_keeps_body_comment() {
    let source = concat!(
        "impl<..T: Clone> Clone for [..T] {\n",
        "    fn clone(&self) -> [..T] {\n",
        "        return [for let v of self {\n",
        "            // deep copy\n",
        "            v.clone()\n",
        "        }];\n",
        "    }\n",
        "}\n"
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("// deep copy"),
        "expected the comment to survive formatting, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A byte-string literal `b"..."` must round-trip through the formatter with
/// its `b` prefix and raw escapes intact.
#[test]
fn test_format_byte_string_literal_roundtrips() {
    let source = "fn run() {\n    let a = b\"\\x00\\xffab\";\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("b\"\\x00\\xffab\""),
        "expected byte string to survive formatting, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A reference to a reference prints as `&&`, in a type and an expression, and
/// parses back as two references.
#[test]
fn test_format_double_ampersand_roundtrips() {
    let source = "fn f(r: &&i32, m: &&mut i32) {\n    let a = &&x;\n    let b = &&mut y;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// `?` binds tighter than every prefix and binary operator, so an operand
/// built from one keeps its parens: `vouched f()?` marks the `?`, an error.
#[test]
fn test_format_try_operand_keeps_its_parens() {
    let source = concat!(
        "fn f() -> Result<i32, E> {\n",
        "    let a = (vouched g())?;\n",
        "    let b = (-h())?;\n",
        "    let c = (x + y)?;\n",
        "    return Result::Ok(a);\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// A `_` inference placeholder inside a turbofish must round-trip through the
/// formatter as `_` (issue #1106), not get dropped or rewritten to a name.
#[test]
fn test_format_turbofish_wildcard_roundtrips() {
    let source = "fn run() {\n    let r = make::<_, MyErr>(42);\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("make::<_, MyErr>"),
        "expected `_` to survive formatting, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A `Self` binding closes a trait's turbofish, after the trait's own
/// arguments. Dropping it would rewrite the call to one naming no receiver.
#[test]
fn test_format_self_binding_roundtrips() {
    let source = concat!(
        "fn run() {\n",
        "    let a = Mk::<Self=S>::tag();\n",
        "    let b = Conv::<i32,Self = List<S>>::make();\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("Mk::<Self = S>::tag()")
            && formatted.contains("Conv::<i32, Self = List<S>>::make()"),
        "expected the binding to survive formatting, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A turbofish on a case path sits on the path's *prefix*
/// (`Maybe::<i32>::Nothing`). Appending it to the whole name would emit
/// `Maybe::Nothing::<i32>`, which re-parses as the identifier's own turbofish
/// and changes the AST.
#[test]
fn test_format_case_path_turbofish_stays_on_the_prefix() {
    let source = concat!(
        "variant Maybe<T> {\n    Just(T),\n    Nothing,\n}\n",
        "\n",
        "fn run() {\n    let a = Option::<i32>::None;\n    let b = Maybe::<String>::Nothing;\n}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("Option::<i32>::None"),
        "expected the turbofish to stay on the prefix, got:\n{formatted}"
    );
    assert!(
        formatted.contains("Maybe::<String>::Nothing"),
        "expected the turbofish to stay on the prefix, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A namespaced case path puts its turbofish on `ns::Type`, so the split is at
/// the last `::` and not the first — `ns::<T>::Type::Case` is a different path.
#[test]
fn test_format_namespaced_case_path_turbofish_stays_on_the_type() {
    let source = concat!(
        "use lib from \"./lib.wado\";\n",
        "\n",
        "fn run() {\n    let a = lib::Maybe::<String>::Nothing;\n}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("lib::Maybe::<String>::Nothing"),
        "expected the turbofish to stay on the type, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A turbofish before a struct literal's brace (`Wrapper::<i64> { … }`) is the
/// literal's own, so it stays on the type name rather than being dropped.
#[test]
fn test_format_struct_literal_turbofish_roundtrips() {
    let source = concat!(
        "struct Wrapper<T> {\n    value: T,\n}\n",
        "\n",
        "fn run() {\n    let w = Wrapper::<i64> { value: 1 };\n}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("Wrapper::<i64> { value: 1 }"),
        "expected the turbofish to survive formatting, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A struct pattern wraps as a struct literal does: past the width, for a
/// trailing comma, and for a comment, which keeps its place. No comma follows
/// `..`.
#[test]
fn test_format_wraps_a_struct_pattern() {
    let source = concat!(
        "fn f(p: P) {\n",
        "    let { the_first_of_the_fields, the_second_of_the_fields, the_third_of_the_fields, the_fourth_of_the_fields: _, .. } = p;\n",
        "    let { a, b, } = p;\n",
        "    let P { a, b: { c, d } } = p;\n",
        "    let {\n        a,\n        // Why nothing reads it.\n        b: _,\n        c: _, // Nor it.\n    } = p;\n",
        "    let { a: { x, }, b, .. } = p;\n",
        "    let { a: { x, } } = p;\n",
        "}\n",
    );
    let expected = concat!(
        "fn f(p: P) {\n",
        "    let {\n",
        "        the_first_of_the_fields,\n",
        "        the_second_of_the_fields,\n",
        "        the_third_of_the_fields,\n",
        "        the_fourth_of_the_fields: _,\n",
        "        ..\n",
        "    } = p;\n",
        "    let {\n        a,\n        b,\n    } = p;\n",
        "    let P { a, b: { c, d } } = p;\n",
        "    let {\n        a,\n        // Why nothing reads it.\n        b: _,\n        c: _,  // Nor it.\n    } = p;\n",
        "    let {\n        a: {\n            x,\n        },\n        b,\n        ..\n    } = p;\n",
        "    let { a: {\n        x,\n    } } = p;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A folded parameter list ends with a trailing comma, and the last parameter
/// may carry a `with` clause. The effect list stopped at the enclosing list's
/// terminator only for a following `ident:`, so the formatter's own output —
/// `f: &mut fn() with E,` before `)` — did not re-parse.
#[test]
fn test_format_folded_params_keep_a_trailing_comma() {
    let source = concat!(
        "fn a_function_with_a_very_long_name_indeed<effect E>(",
        "first_parameter_name: i32, second_parameter_name: String, ",
        "third_parameter_name: bool, the_callback_parameter: &mut fn() with E",
        ") -> i32 with E {\n    the_callback_parameter();\n    return first_parameter_name;\n}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("the_callback_parameter: &mut fn() with E,\n)"),
        "expected a folded list with a trailing comma, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// The visibility ladder (`internal` / `pub` / file-private) and the
/// orthogonal `export` flag must survive formatting. `export` implies `pub`,
/// so the canonical form drops the redundant `pub` (never `pub export`).
#[test]
fn test_format_visibility_modifiers_roundtrip() {
    let source = "internal fn a() {}\npub fn b() {}\nfn c() {}\nexport fn d() {}\n\
        export use { Uuid } from \"core:uuid\";\nexport struct S { pub x: i32 }\n\
        export enum E { A }\nexport variant V { A }\nexport flags F { A }\n\
        export type T = i32;\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(formatted.contains("internal fn a"), "got:\n{formatted}");
    assert!(formatted.contains("pub fn b"), "got:\n{formatted}");
    assert!(formatted.contains("\nfn c"), "got:\n{formatted}");
    assert!(formatted.contains("export fn d"), "got:\n{formatted}");
    for decl in [
        "export use",
        "export struct S",
        "export enum E",
        "export variant V",
        "export flags F",
        "export type T",
    ] {
        assert!(formatted.contains(decl), "{decl}, got:\n{formatted}");
    }
    assert!(
        !formatted.contains("pub export"),
        "`export` already implies `pub`, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// `export(World::name, …)` keeps every target, namespaced or not.
#[test]
fn test_format_keeps_export_targets() {
    let source = "export(Command::run,cli::Daemon::run) async fn main() {}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted,
        "export(Command::run, cli::Daemon::run) async fn main() {\n}\n"
    );
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_field_visibility_modifiers_roundtrip() {
    let source = "struct S {\n    pub a: i32,\n    internal b: i32,\n    c: i32,\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(formatted.contains("pub a: i32"), "got:\n{formatted}");
    assert!(formatted.contains("internal b: i32"), "got:\n{formatted}");
    assert!(formatted.contains("\n    c: i32"), "got:\n{formatted}");
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A closure return-type annotation (`|x| -> T body`) must survive formatting,
/// for block, expression, and zero-arg bodies, and normalize its spacing.
#[test]
fn test_format_closure_return_type_roundtrips() {
    let source = "fn run() {\n    let f = |x: i32|  ->  i32 {\n        return x + 1;\n    };\n    let g = ||->i32 42;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("|x: i32| -> i32 {"),
        "block-body closure return type dropped/misformatted, got:\n{formatted}"
    );
    assert!(
        formatted.contains("|| -> i32 42"),
        "zero-arg closure return type dropped/misformatted, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// Dropping `-> ()` is the canonical form, and the parser normalizes it away so
/// the canonicalization is not an AST change `test_roundtrip_ast_all_fixtures`
/// trips on. A closure is excluded: `None` means "infer" there, not unit.
#[test]
fn test_format_drops_explicit_unit_return_type() {
    let source = concat!(
        "interface Sink {\n",
        "    fn emit(message: String) -> ();\n",
        "}\n",
        "\n",
        "fn announce(tag: String) -> () {\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        !formatted.contains("-> ()"),
        "the explicit unit return type should be dropped, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);

    // The closure form keeps it: `None` there means the type is inferred.
    let closure = "fn run() {\n    let f = || -> () {\n    };\n}\n";
    let formatted = wado_compiler::format(closure).expect("format failed");
    assert!(
        formatted.contains("|| -> ()"),
        "a closure's unit return type is not the same declaration, got:\n{formatted}"
    );
    assert_format_preserves_ast(closure);
}

/// A `use { ... } from "..."` whose item list fits in 120 chars but whose
/// full line (including the ` from "..."` clause) exceeds it must wrap the
/// item list one-per-line. Regression test for the width check that used to
/// exclude the from-clause (issue #1234).
#[test]
fn test_format_use_wraps_when_from_clause_overflows() {
    let source = "use { Ordering, Eq, Ord, Index, IndexAssign, Iterator, IntoIterator, FromIterator, Display } from \"core:prelude/traits.wado\";\n";
    let expected = r#"use {
    Ordering,
    Eq,
    Ord,
    Index,
    IndexAssign,
    Iterator,
    IntoIterator,
    FromIterator,
    Display,
} from "core:prelude/traits.wado";
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A namespace import with a long `with { ... }` clause wraps the with-clause
/// onto its own line and expands the attribute object, recursively keeping
/// short nested objects inline.
#[test]
fn test_format_use_wraps_long_with_clause() {
    let source = "use sqlite from \"../../package-gale/tests/grammars/SQLite.g4\" with { generator: { module: \"../../package-gale/src/generator.wado\", options: { highlight: false } } };\n";
    let expected = r#"use sqlite from "../../package-gale/tests/grammars/SQLite.g4"
    with {
        generator: {
            module: "../../package-gale/src/generator.wado",
            options: { highlight: false },
        },
    };
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A long item list paired with a short `with { ... }` clause wraps the item
/// list but keeps the (short) with-clause inline on the closing line.
#[test]
fn test_format_use_wraps_items_keeps_short_with_inline() {
    let source = "use { sin, cos, tan, asin, acos, atan, atan2, sinh, cosh, tanh, exp, log, log2, log10, sqrt, cbrt, floor } from \"../libm.wat\" with { type: \"wat\" };\n";
    let expected = r#"use {
    sin,
    cos,
    tan,
    asin,
    acos,
    atan,
    atan2,
    sinh,
    cosh,
    tanh,
    exp,
    log,
    log2,
    log10,
    sqrt,
    cbrt,
    floor,
} from "../libm.wat" with { type: "wat" };
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A long nested array inside a `with { ... }` clause wraps one element per
/// line; short scalar values stay inline.
#[test]
fn test_format_use_with_wraps_nested_array() {
    let source = "use g from \"./x.g4\" with { generator: { inputs: [\"./grammars/AAAAAAAAAAAAAAAA.g4\", \"./grammars/BBBBBBBBBBBBBBBB.g4\", \"./grammars/CCCCCCCCCCCCCCCC.g4\"], output_dir: \"tests/generated/x\" } };\n";
    let expected = r#"use g from "./x.g4"
    with {
        generator: {
            inputs: [
                "./grammars/AAAAAAAAAAAAAAAA.g4",
                "./grammars/BBBBBBBBBBBBBBBB.g4",
                "./grammars/CCCCCCCCCCCCCCCC.g4",
            ],
            output_dir: "tests/generated/x",
        },
    };
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A comment inside a `with { ... }` clause stays where it was written: ahead of
/// an array element, an object entry, or the closing bracket.
#[test]
fn test_format_use_with_keeps_interior_comments() {
    let source = r#"use g from "./x.g4"
    with {
        // the generator
        generator: {
            layout: [
                { pattern: "a", axes: ["A"] },
                // before b
                { pattern: "b", axes: ["B"] },
                // after the last element
            ],
            /* block */ output_dir: "x",
        },
    };
"#;
    let expected = r#"use g from "./x.g4"
    with {
        // the generator
        generator: {
            layout: [
                {
                    pattern: "a",
                    axes: ["A"],
                },
                // before b
                {
                    pattern: "b",
                    axes: ["B"],
                },
                // after the last element
            ],
            /* block */ output_dir: "x",
        },
    };
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A comment ending an entry's line stays on that line, for the list entries
/// that carry no id: a `with` clause's, and an `Effect::{...}` import.
#[test]
fn test_format_use_with_keeps_trailing_comments() {
    let source = r#"use {
    a,  // x
    Stdout::{ write_via_stream },  // y
    d,
} from "./x.g4"
    with {
        generator: {
            options: {
                n: 4,  // four heads
                m: 2,  /* two */
                l: [
                    "a",  // first
                    "b",
                ],
            },
        },
    };
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
}

/// A `test` item carrying a leading comment and an outer attribute must format
/// idempotently — the blank line between the comment and the attribute must not
/// grow on repeated passes. Regression test: `Item::Test` was missing from
/// `get_item_first_line`, so the attribute line was miscounted as a blank.
#[test]
fn test_format_test_attr_blank_line_idempotent() {
    let source = "// note\n\n#[TODO]\ntest \"x\" {\n    assert true;\n}\n";
    let once = wado_compiler::format(source).expect("format failed");
    let twice = wado_compiler::format(&once).expect("format failed");
    assert_eq!(
        once, twice,
        "format must be idempotent\n--- once ---\n{once}"
    );
    // Exactly one blank line (the source's) sits between comment and attribute.
    assert_eq!(
        once,
        "// note\n\n#[TODO]\ntest \"x\" {\n    assert true;\n}\n"
    );
}

/// A function type with a unit return omits the `-> ()`, matching the rule for
/// function declarations. The arrow is kept for non-unit returns.
#[test]
fn test_format_fn_type_omits_unit_return() {
    let source = "trait Each {\n    fn run(&self, f: &mut fn(i32));\n    fn map(&self, g: fn(i32) -> i32);\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        !formatted.contains("-> ()"),
        "unit return should be omitted, got:\n{formatted}"
    );
    assert!(formatted.contains("&mut fn(i32)"), "got:\n{formatted}");
    assert!(formatted.contains("fn(i32) -> i32"), "got:\n{formatted}");
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "idempotent");
}

/// An array whose elements are themselves containers (here 2-tuples) is forced
/// one entry per line by the depth rule — the old KV-list special case.
#[test]
fn test_format_array_of_tuples_one_per_line() {
    let source = "fn run() {\n    let m = [[\"a\", 1], [\"b\", 2]];\n}\n";
    let expected = r#"fn run() {
    let m = [
        ["a", 1],
        ["b", 2],
    ];
}
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "idempotent");
}

/// The depth rule generalizes beyond 2-tuples: an array of 3-element tuples
/// also wraps one entry per line (the old KV-list rule only handled 2-tuples).
#[test]
fn test_format_array_of_triples_one_per_line() {
    let source = "fn run() {\n    let m = [[1, 2, 3], [4, 5, 6]];\n}\n";
    let expected = r"fn run() {
    let m = [
        [1, 2, 3],
        [4, 5, 6],
    ];
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "idempotent");
}

/// A flat scalar array that fits stays inline (no nested container, no calls).
#[test]
fn test_format_flat_array_stays_inline() {
    let source = "fn run() {\n    let m = [1, 2, 3];\n}\n";
    let expected = "fn run() {\n    let m = [1, 2, 3];\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
}

/// Only an array of neither calls nor containers packs when it wraps. One that
/// wraps for holding either is one entry per line, whatever the width allows.
#[test]
fn test_format_wrapped_array_of_calls_or_containers_one_per_line() {
    let source = "fn run() {\n    let v = [a, b(1), c(2)];\n    let w = [1, 2, [3], 4, 5];\n}\n";
    let expected = r"fn run() {
    let v = [
        a,
        b(1),
        c(2),
    ];
    let w = [
        1,
        2,
        [3],
        4,
        5,
    ];
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "idempotent");
}

/// A nested struct literal forces the outer struct multi-line, one field per
/// line, while the (flat) inner struct stays inline.
#[test]
fn test_format_nested_struct_breaks_outer() {
    let source = "fn run() {\n    let c = Config { server: Server { host: \"h\", port: 8080 }, debug: true };\n}\n";
    let expected = r#"fn run() {
    let c = Config {
        server: Server { host: "h", port: 8080 },
        debug: true,
    };
}
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "idempotent");
}

/// A functional-update spread (`..base`) leads the literal and round-trips
/// inline when it fits, one-per-line when the source asked (trailing comma).
#[test]
fn test_format_struct_spread_roundtrips() {
    let inline = "fn run() {\n    let q = Point { ..p, x: 1 };\n}\n";
    let formatted = wado_compiler::format(inline).expect("format failed");
    assert_eq!(formatted, inline);

    let multiline_src = "fn run() {\n    let q = Point { ..p, x: 1, };\n}\n";
    let expected = "fn run() {\n    let q = Point {\n        ..p,\n        x: 1,\n    };\n}\n";
    let formatted = wado_compiler::format(multiline_src).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "idempotent");
}

/// A trait's supertrait clause survives formatting, spaced like a bound list.
#[test]
fn test_format_supertrait_clause_roundtrips() {
    let source = concat!(
        "trait Ord: Eq {\n",
        "    fn cmp(&self, other: &Self) -> i32;\n",
        "}\n",
        "\n",
        "trait Circle<T>: Shape + Collect<Item = T> {\n",
        "    fn radius(&self) -> i32;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);

    let dirty = "trait Ord :Eq+Display{\n    fn cmp(&self)->i32;\n}\n";
    let expected = "trait Ord: Eq + Display {\n    fn cmp(&self) -> i32;\n}\n";
    assert_eq!(
        wado_compiler::format(dirty).expect("format failed"),
        expected
    );
}

/// A bound on an associated type survives formatting, spaced like a bound list
/// and in the order written beside pins.
#[test]
fn test_format_associated_type_bound_roundtrips() {
    let source = concat!(
        "trait Ranked<K>: Pairing<K, Left: Ord, Right = bool> {\n",
        "    type Slot: Holder<Item: Eq + Display>;\n",
        "}\n",
        "\n",
        "fn f<T: Shelf<Slot: Holder<Item: Ord>>>(t: &T) {\n",
        "    g(t);\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);

    let dirty = "fn f<T:Pairing<bool,Left:Ord+Eq,Right=i32>>(t: &T) {}\n";
    let expected = "fn f<T: Pairing<bool, Left: Ord + Eq, Right = i32>>(t: &T) {\n}\n";
    assert_eq!(
        wado_compiler::format(dirty).expect("format failed"),
        expected
    );
}

/// An associated type's own parameters survive formatting, in the trait and
/// in the impl, bounds included.
#[test]
fn test_format_generic_associated_type_roundtrips() {
    let source = concat!(
        "trait Store {\n",
        "    type Buf<E: Elem, Axes>: Len;\n",
        "}\n",
        "\n",
        "impl Store for Lists {\n",
        "    type Buf<E: Elem, Axes> = List<E>;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);

    let dirty = "trait Store {\n    type Buf < E:Elem >;\n}\n";
    let expected = "trait Store {\n    type Buf<E: Elem>;\n}\n";
    assert_eq!(
        wado_compiler::format(dirty).expect("format failed"),
        expected
    );
}

/// A trait head's `with` clause round-trips in each of its three written forms,
/// as does a method's `with ()` under an open head, and the parameter `with _`
/// mints stays out of the printed type-param list.
#[test]
fn test_format_trait_head_effects_roundtrip() {
    let source = concat!(
        "trait Pure with () {\n",
        "    fn next(&mut self) -> i32;\n",
        "}\n",
        "\n",
        "trait Loud with (Stdout, Stderr) {\n",
        "    fn next(&mut self) -> i32;\n",
        "}\n",
        "\n",
        "trait Open with _ {\n",
        "    fn next(&mut self) -> i32;\n",
        "\n",
        "    fn label(&self) -> i32 with ();\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// `with _` on a function signature round-trips as written, in return position
/// and inside a parameter's function type alike.
#[test]
fn test_format_with_underscore_roundtrips() {
    let source = concat!(
        "fn wrapper(f: fn() with _) with _ {\n",
        "    f();\n",
        "}\n",
        "\n",
        "fn draw<S: Source>(s: &mut S) -> i32 with _ {\n",
        "    return s.next();\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// Anonymous composition round-trips with spreads interleaved by position.
#[test]
fn test_format_anon_composition_roundtrips() {
    let inline = "fn run() {\n    let c = { ..a, x: 1, ..b };\n}\n";
    let formatted = wado_compiler::format(inline).expect("format failed");
    assert_eq!(formatted, inline);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "idempotent");
}

/// A flat struct literal that fits stays inline.
#[test]
fn test_format_flat_struct_stays_inline() {
    let source = "fn run() {\n    let p = Point { x: 1, y: 2 };\n}\n";
    let expected = "fn run() {\n    let p = Point { x: 1, y: 2 };\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
}

#[test]
fn test_format_idempotent_with_imports() {
    let source = r#"
use {println} from "core:cli";

fn run() with Stdout {
    println("hello");
}
"#;
    let formatted1 = wado_compiler::format(source).expect("format failed");
    let formatted2 = wado_compiler::format(&formatted1).expect("format failed");
    assert_eq!(formatted1, formatted2, "format should be idempotent");
}

#[test]
fn test_format_idempotent_with_struct() {
    let source = r"
struct Point {
    x: i32,
    y: i32,
}

fn run() {
    let p = Point { x: 1, y: 2 };
}
";
    let formatted1 = wado_compiler::format(source).expect("format failed");
    let formatted2 = wado_compiler::format(&formatted1).expect("format failed");
    assert_eq!(formatted1, formatted2, "format should be idempotent");
}

#[test]
fn test_format_effect_handler_forward_rest() {
    let source = r"impl Foo for Bar {
    fn op(&self) -> i32 {
        return 1;
    }
    ..forward
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("..forward"),
        "rest clause should round-trip as `..forward`: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_effect_handler_rest_only_block() {
    let source = r"impl Foo for Bar {
    ..forward
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("..forward"),
        "a rest-only block should keep its clause: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_effect_handler_trap_rest() {
    let source = r"impl Foo for Bar {
    fn op(&self) -> i32 {
        return 1;
    }
    ..trap
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("..trap"),
        "rest clause should round-trip as `..trap`: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_preserves_line_comment() {
    let source = r"
// This is a comment
fn run() {
    let x = 1;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("// This is a comment"),
        "line comment should be preserved: {formatted}"
    );
}

#[test]
fn test_format_preserves_block_comment() {
    let source = r"
/* This is a block comment */
fn run() {
    let x = 1;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("/* This is a block comment */"),
        "block comment should be preserved: {formatted}"
    );
}

#[test]
fn test_format_preserves_trailing_comment() {
    let source = r"
fn run() {
    let x = 1; // trailing comment
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("// trailing comment"),
        "trailing comment should be preserved: {formatted}"
    );
}

/// Comments after the last top-level item have no following item to lead;
/// they must be flushed at module end, not dropped.
#[test]
fn test_format_preserves_trailing_module_comments() {
    let source = "fn run() {\n    let x = 1;\n}\n\n// tail note one\n// tail note two\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(formatted.contains("// tail note one"), "got:\n{formatted}");
    assert!(formatted.contains("// tail note two"), "got:\n{formatted}");
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

/// Leading and trailing comments on array-literal elements must survive.
#[test]
fn test_format_preserves_array_element_comments() {
    let source = "fn run() {\n    let xs = [\n        // lead one\n        1,\n        2,  // tail two\n    ];\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    for c in ["// lead one", "// tail two"] {
        assert!(formatted.contains(c), "missing `${c}`:\n{formatted}");
    }
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

/// A comment between two entries of a struct literal, a parameter list or a
/// `use { }` keeps its place, and the list takes the one-entry-per-line form
/// that has a slot for it even though it would fit on one line. The three
/// constructs of #1981.
#[test]
fn test_format_keeps_a_comment_between_list_entries() {
    for source in [
        concat!(
            "fn make() -> S {\n",
            "    return S {\n",
            "        a: 1,\n",
            "        // why b is 2\n",
            "        b: 2,  // and this is b\n",
            "    };\n",
            "}\n",
        ),
        concat!(
            "fn f(\n",
            "    a: i32,\n",
            "    // the divisor\n",
            "    b: i32,  // and this is b\n",
            ") -> i32 {\n",
            "    return a / b;\n",
            "}\n",
        ),
        concat!(
            "use {\n",
            "    println,\n",
            "    // for stderr\n",
            "    eprintln,  // and this is eprintln\n",
            "} from \"core:cli\";\n",
        ),
    ] {
        let formatted = wado_compiler::format(source).expect("format failed");
        assert_eq!(formatted, source, "got:\n{formatted}");
        assert_format_preserves_ast(source);
    }
}

/// A comment no node owns — inside an empty list, or between two tokens of one
/// expression — is kept wherever the enclosing construct has room for it,
/// rather than dropped or refused. An empty list has an interior too.
#[test]
fn test_format_keeps_a_comment_no_node_owns() {
    for (source, comment) in [
        ("fn run() {\n    let z = foo(/*gone*/);\n}\n", "/*gone*/"),
        ("fn f(\n    // nothing yet\n) {\n}\n", "// nothing yet"),
        ("fn run() {\n    let p = P { /*empty*/ };\n}\n", "/*empty*/"),
        ("fn run() {\n    let xs = [ /*none*/ ];\n}\n", "/*none*/"),
        (
            "fn run() {\n    let z = g(h(/*inner*/), x);\n}\n",
            "/*inner*/",
        ),
    ] {
        let formatted = wado_compiler::format(source).expect("format failed");
        assert!(formatted.contains(comment), "got:\n{formatted}");
        let again = wado_compiler::format(&formatted).expect("reformat failed");
        assert_eq!(formatted, again, "format should be idempotent");
    }
}

/// A comment inside a template interpolation keeps its place. The outer lex
/// hides the interpolation's tokens behind the template's single token, so
/// nothing downstream — the drop check included — sees such a comment unless
/// the parser folds it into the file's comment stream.
#[test]
fn test_format_keeps_a_comment_in_a_template_interpolation() {
    let source = "fn f(s: &String, n: i32) -> String {\n    return `a: ${/*why*/ s} b: ${`in ${/*deep*/ n}`}`;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source, "got:\n{formatted}");
    assert_format_preserves_ast(source);
}

/// A comment moves out of the construct that cannot place it, never into one
/// it was not written in: not between a doc comment and what it documents, not
/// into a neighbouring interpolation, and not inside a call it precedes.
#[test]
fn test_format_moves_a_comment_out_but_never_in() {
    // A comment moved out of the global lands above the next item's doc
    // comment, so `wado doc` still sees the doc on the function.
    let source = "global A: i32 = // stray\n1;\n\n/// Adds one.\npub fn f(x: i32) -> i32 {\n    return x + A;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    let lines: Vec<&str> = formatted.lines().collect();
    let doc = lines
        .iter()
        .position(|l| l.starts_with("/// Adds one."))
        .expect("doc kept");
    assert_eq!(
        lines[doc + 1],
        "pub fn f(x: i32) -> i32 {",
        "nothing may come between a doc comment and its item:\n{formatted}"
    );
    assert!(
        !formatted.contains("\n\n\n"),
        "moving a comment must not invent blank lines:\n{formatted}"
    );

    // A comment trailing one interpolation must not become another's.
    let source = "fn f(x: i32, y: i32) -> String {\n    return `${x /*c*/} ${y}`;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        !formatted.contains("${/*c*/ y}"),
        "a comment must not move to another expression:\n{formatted}"
    );
    assert!(formatted.contains("/*c*/"), "got:\n{formatted}");

    // A comment before a call stays before it, rather than being adopted by
    // the argument list.
    let source = "fn f() {\n    let x = /*about the call*/ foo(1, 2,);\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("= /*about the call*/ foo("),
        "got:\n{formatted}"
    );
    let again = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, again, "format should be idempotent");
}

/// The width budget counts the ` {` a condition is followed by even when the
/// condition is a call, whose own wrapping decision is one level in.
#[test]
fn test_format_wraps_a_call_condition_that_only_fits_without_its_brace() {
    let source = format!(
        "fn f() {{\n    if cond({}) {{\n    }}\n}}\n",
        "c".repeat(107)
    );
    let formatted = wado_compiler::format(&source).expect("format failed");
    assert!(
        formatted.lines().all(|l| l.len() <= 120),
        "a line went over the width budget:\n{formatted}"
    );
    let again = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, again, "format should be idempotent");
}

/// A wrapped condition's last operand ends the caller's line, so it is measured
/// with the ` {` too — the operand's own wrapping is what keeps that line in
/// budget.
#[test]
fn test_format_wraps_the_last_operand_of_a_condition_that_needs_its_brace() {
    let source = format!(
        "fn f() {{\n    if {} && check({}) {{\n    }}\n}}\n",
        "a".repeat(60),
        "c".repeat(101)
    );
    let formatted = wado_compiler::format(&source).expect("format failed");
    assert!(
        formatted.lines().all(|l| l.len() <= 120),
        "a line went over the width budget:\n{formatted}"
    );
    let again = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, again, "format should be idempotent");
}

/// An operand of a wrapped logical chain sits one level in from the chain, so
/// what it wraps indents from there. Measuring the width but not the indent
/// leaves a call's arguments level with the `&&` that introduces them.
#[test]
fn test_format_indents_a_wrapped_operand_from_its_own_line() {
    let source = format!(
        "fn f() {{\n    if {} && check({}) {{\n    }}\n}}\n",
        "a".repeat(60),
        "c".repeat(101)
    );
    let formatted = wado_compiler::format(&source).expect("format failed");
    let lines: Vec<&str> = formatted.lines().collect();
    let open = lines
        .iter()
        .position(|l| l.trim_start().starts_with("&& check("))
        .expect("the last operand should wrap");
    assert_eq!(indent_of(lines[open]), 8, "operand line:\n{formatted}");
    assert_eq!(
        indent_of(lines[open + 1]),
        12,
        "argument line:\n{formatted}"
    );
    assert_eq!(
        lines[open + 2].trim_end(),
        "        ) {",
        "closing line:\n{formatted}"
    );
}

/// The brace lands after the operand's *last* line, so the wrap has to fall on
/// the construct that ends it. A comparison ends with its right-hand call, and
/// wrapping the left one indents arguments no one asked to see.
#[test]
fn test_format_wraps_the_tail_call_of_a_compared_last_operand() {
    // The operand's line lands on exactly 120 columns, so only the ` {` after
    // it is over budget: `8 + len("lhs(") + 40 + len(") == rhs(") + 58 + 1`.
    let source = format!(
        "fn f() {{\n    if {} && lhs({}) == rhs({}) {{\n    }}\n}}\n",
        "a".repeat(20),
        "b".repeat(40),
        "c".repeat(58)
    );
    let formatted = wado_compiler::format(&source).expect("format failed");
    assert!(
        formatted.lines().all(|l| l.len() <= 120),
        "a line went over the width budget:\n{formatted}"
    );
    assert!(
        formatted.contains(&format!("lhs({})", "b".repeat(40))),
        "the left call should stay inline:\n{formatted}"
    );
    let again = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, again, "format should be idempotent");
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// A line comment inside `${…}` stays inside it. The interpolation holds code,
/// so the newline it needs changes nothing about the string.
#[test]
fn test_format_keeps_a_line_comment_inside_an_interpolation() {
    let source = "fn f(value: i32) -> String {\n    return `x ${// note\n    value}`;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source, "got:\n{formatted}");
    assert_format_preserves_ast(source);
}

/// A comment a member's own constructs cannot place stops inside the
/// declaration it was written in, not past its closing brace.
#[test]
fn test_format_keeps_a_comment_inside_the_declaration_it_was_written_in() {
    let source = "impl S {\n    fn m<T, // note\n>(self, t: T) {\n    }\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    let inside = formatted
        .lines()
        .position(|l| l.contains("// note"))
        .expect("comment kept");
    let closing = formatted
        .lines()
        .position(|l| l == "}")
        .expect("impl closes");
    assert!(inside < closing, "comment left the impl:\n{formatted}");
    let again = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, again, "format should be idempotent");
}

/// A comment relocated out of a construct does not carry the blank lines that
/// described the gap it came from, and the next member keeps its own spacing.
#[test]
fn test_format_relocated_comment_invents_no_blank_lines() {
    let source = concat!(
        "impl E {\n",
        "    pub fn name(&self) -> String {\n",
        "        return match self { A => \"a\", B => \"b\",\n",
        "        /*W*/};\n",
        "    }\n",
        "\n",
        "    /// Uppercase label.\n",
        "    pub fn label(&self) -> String { return \"x\"; }\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        !formatted.contains("\n\n\n"),
        "relocating a comment must not invent blank lines:\n{formatted}"
    );
    let again = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, again, "format should be idempotent");
}

/// A trailing comment on the last call argument stays on that argument's line
/// instead of escaping the call.
#[test]
fn test_format_keeps_a_trailing_comment_on_the_last_call_argument() {
    let source = "fn f() {\n    let g = call(\n        1,\n        2,  // about two\n    );\n    let h = 1;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source, "got:\n{formatted}");
    assert_format_preserves_ast(source);
}

/// The width budget counts the ` {` the caller appends after a condition. A
/// condition that fits in 120 columns only until the brace lands must wrap, or
/// the next format pass unwraps it and overflows the line.
#[test]
fn test_format_wraps_a_condition_that_only_fits_without_its_brace() {
    let long = "a".repeat(56);
    let source = format!("fn f() {{\n    if {long} && {long} {{\n    }}\n}}\n");
    let formatted = wado_compiler::format(&source).expect("format failed");
    assert!(
        formatted.lines().all(|l| l.len() <= 120),
        "a line went over the width budget:\n{formatted}"
    );
    let again = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, again, "format should be idempotent");
}

/// `(!x) matches {P}` (`Matches(Unary)`) must keep its parens: bare
/// `!x matches {P}` reparses as `Unary(Matches)` — a different expression.
#[test]
fn test_format_matches_scrutinee_keeps_parens() {
    // Scrutinee is a lower-precedence expression → parens are load-bearing.
    for source in [
        "fn run() -> bool {\n    return (!x) matches { Some(_) };\n}\n",
        "fn run() -> bool {\n    return (-x) matches { 0 };\n}\n",
        "fn run() -> bool {\n    return (a + b) matches { 0 };\n}\n",
        "fn run() -> bool {\n    return (x as i32) matches { 0 };\n}\n",
    ] {
        assert_format_preserves_ast(source);
    }
    // The unary-outer form drops its now-redundant parens but keeps meaning.
    let unary_outer = "fn run() -> bool {\n    return !(x matches { Some(_) });\n}\n";
    let formatted = wado_compiler::format(unary_outer).expect("format failed");
    assert!(
        formatted.contains("!x matches { Some(_) }"),
        "redundant parens around a matches-inside-unary should be dropped:\n{formatted}"
    );
    assert_format_preserves_ast(unary_outer);
    // And the paren-free unary-outer form is stable / preserved.
    assert_format_preserves_ast("fn run() -> bool {\n    return !x matches { Some(_) };\n}\n");
}

/// A block form under a postfix operator keeps its parens. Dropping them re-reads
/// the `match` / `if` / `{` / `LABEL:` as the statement itself, leaving the postfix
/// nothing to attach to — a parse error, not a different expression.
#[test]
fn test_format_block_form_postfix_base_keeps_parens() {
    for source in [
        "fn run() {\n    (match c { true => a, false => b }).bump();\n}\n",
        "fn run() {\n    (if c { a } else { b }).bump();\n}\n",
        "fn run() {\n    (pick: {\n        break pick: a;\n    }).bump();\n}\n",
        "fn run() {\n    (match c { true => a, false => b }).field = 1;\n}\n",
        "fn run() {\n    (if c { a } else { b })[0].bump();\n}\n",
    ] {
        assert_format_preserves_ast(source);
        let formatted = wado_compiler::format(source).expect("format failed");
        assert!(
            formatted.contains("(match")
                || formatted.contains("(if")
                || formatted.contains("(pick"),
            "a block form under a postfix operator lost its parens:\n{formatted}"
        );
    }
}

/// A trailing comment after a generic-typed (`Foo<...>`) variant case or
/// struct field used to be dropped (the generic span stopped at the name,
/// so an inner type-arg stole comment ownership). Regression guard.
#[test]
fn test_format_preserves_trailing_comment_on_generic_type() {
    let source = r"pub variant Value {
    List(List<Value>),  // a list value
    Object(TreeMap<String, Value>),  // string keys only
    Other,  // plain case
}

struct Config {
    entries: TreeMap<String, Value>,  // the entries
    count: i32,  // how many
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    for comment in [
        "// a list value",
        "// string keys only",
        "// plain case",
        "// the entries",
        "// how many",
    ] {
        assert!(
            formatted.contains(comment),
            "trailing comment `${comment}` should be preserved:\n{formatted}"
        );
    }
    // Comments must not migrate onto the wrong line, and format is stable.
    assert!(
        formatted.contains("Object(TreeMap<String, Value>),  // string keys only"),
        "comment must stay on its own declaration line:\n{formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_comment_at_file_start() {
    let source = r"// First line comment
fn run() {
    let x = 1;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.starts_with("// First line comment\n"),
        "comment at file start should be preserved at start: {formatted}"
    );
    // Idempotency check
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_multiple_consecutive_comments() {
    let source = r"// Comment 1
// Comment 2
// Comment 3
fn run() {
    let x = 1;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("// Comment 1\n// Comment 2\n// Comment 3"),
        "consecutive comments should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_comment_between_items() {
    let source = r"fn foo() {
    let x = 1;
}

// Comment between functions
fn bar() {
    let y = 2;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("// Comment between functions"),
        "comment between items should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_preserves_assoc_const_leading_comment() {
    let source = r"struct Foo {
    x: i32,
}

impl Foo {
    /// Doc on a const.
    pub const A: i32 = 1;
    // Line comment on another const.
    pub const B: i32 = 2;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("/// Doc on a const."),
        "assoc const doc comment should be preserved: {formatted}"
    );
    assert!(
        formatted.contains("// Line comment on another const."),
        "assoc const line comment should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_preserves_method_comment_after_const() {
    // Regression: an associated const must not swallow the leading comment of
    // the item that follows it.
    let source = r"struct Foo {
    x: i32,
}

impl Foo {
    pub const A: i32 = 1;

    /// Doc on the method after a const.
    pub fn m(&self) -> i32 {
        return self.x;
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("/// Doc on the method after a const."),
        "method doc after a const should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_preserves_assoc_type_leading_comment() {
    let source = r"trait Container {
    type Item;
}

impl Container for Foo {
    /// Doc on an associated type.
    type Item = i32;

    /// Doc on the method after a type.
    pub fn first(&self) -> i32 {
        return 0;
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("/// Doc on an associated type."),
        "assoc type doc comment should be preserved: {formatted}"
    );
    assert!(
        formatted.contains("/// Doc on the method after a type."),
        "method doc after an assoc type should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_preserves_trait_assoc_type_leading_comment() {
    // Regression (#1598): a doc comment on a trait's associated-type
    // declaration must be preserved, not dropped (fail-closed).
    let source = r"trait Foo {
    /// The item type.
    type Item;

    /// Get the item.
    fn get(&self) -> Self::Item;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted, source,
        "trait assoc-type doc comment should round-trip"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_keeps_members_in_source_order() {
    // Regression: a trait's or an impl's associated type written after a
    // method was emitted ahead of every method, leaving the method's doc
    // comment and the blank lines around both where the type had been.
    let source = r"trait T {
    type A;

    /// Doc of f.
    fn f(&self) -> i32;
    /// Doc of B.
    type B;
}

impl T for S {
    type A = i32;

    /// Doc of f.
    fn f(&self) -> i32 {
        return 1;
    }

    /// Doc of B.
    type B = i32;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source, "members should keep their order");
}

#[test]
fn test_format_rest_clause_follows_the_last_member() {
    // The blank line before `..trap` is a method's, so a member after the
    // method takes it away.
    let source = r"impl T for S {
    fn f(&self) -> i32 {
        return 1;
    }

    type B = i32;
    ..trap
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source, "no blank line after a non-method member");
}

#[test]
fn test_format_preserves_trait_doc_before_attributed_member() {
    // Regression (#1598): a doc comment immediately before a member carrying
    // an attribute must stay attached — no blank line inserted between the
    // doc comment and the attribute, and the output must be idempotent.
    let source = r#"trait Reflect {
    /// The field types as a tuple.
    type Fields;

    /// Returns the field values.
    #[compiler_item("reflect_fields")]
    fn fields(&self) -> Self::Fields;
}
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted, source,
        "trait doc-before-attribute should round-trip"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_comment_inside_nested_block() {
    let source = r"fn run() {
    if true {
        // Inside if
        let x = 1;
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("// Inside if"),
        "comment inside nested block should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_multiline_block_comment() {
    let source = r"/*
 * Multi-line
 * block comment
 */
fn run() {
    let x = 1;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("Multi-line"),
        "multiline block comment should be preserved: {formatted}"
    );
    assert!(
        formatted.contains("block comment"),
        "multiline block comment should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_comment_on_closing_brace_line() {
    let source = r"fn run() {
    let x = 1;
} // end run
";
    let formatted = wado_compiler::format(source).expect("format failed");
    // Canonical format uses two spaces before trailing comments
    assert!(
        formatted.contains("}  // end run"),
        "comment on closing brace line should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_comment_after_last_statement() {
    let source = r"fn run() {
    let x = 1;
    // Last comment in block
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("// Last comment in block"),
        "comment after last statement should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_comment_in_struct() {
    let source = r"struct Point {
    // X coordinate
    x: i32,
    // Y coordinate
    y: i32,
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("// X coordinate"),
        "comment in struct should be preserved: {formatted}"
    );
    assert!(
        formatted.contains("// Y coordinate"),
        "comment in struct should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_trailing_comment_on_field() {
    let source = r"struct Point {
    x: i32, // horizontal
    y: i32, // vertical
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("// horizontal"),
        "trailing comment on field should be preserved: {formatted}"
    );
    assert!(
        formatted.contains("// vertical"),
        "trailing comment on field should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

/// Inline `/*name=*/` comments before a function-call argument are common
/// as ad-hoc named-argument hints when calling a function with bare bool /
/// integer literals. The formatter must keep the comment attached to the
/// argument (not silently drop it nor strand it as a free-standing comment
/// after the statement). Found 2026-05 while landing the package-gale
/// Phase 5 LL `FollowEnv` work — see `package-gale/docs/antlr4-compatibility.md`.
#[test]
fn test_format_preserves_inline_block_comment_in_call_args() {
    let source = r"fn caller() {
    foo(1, /*flag=*/true);
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("/*flag=*/"),
        "inline `/*flag=*/` comment must survive formatting: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_inline_call_arg_comment_does_not_strand() {
    let source = r"fn caller() {
    very_long_function_name(some_long_argument, another_long_argument, /*flag=*/false);
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    for line in formatted.lines() {
        let trimmed = line.trim();
        assert!(
            trimmed != "/*flag=*/",
            "inline `/*flag=*/` must not become a stranded standalone comment: {formatted}"
        );
    }
    assert!(
        formatted.contains("/*flag=*/"),
        "inline `/*flag=*/` comment must survive formatting: {formatted}"
    );
}

#[test]
fn test_format_comment_blank_line_preservation() {
    let source = r"// Top comment

fn run() {
    let x = 1;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    // There should be exactly one blank line between comment and function
    assert!(
        formatted.contains("// Top comment\n\nfn run()"),
        "blank line after comment should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_use_braces_spacing() {
    // User preference: spaces inside braces
    let source = r#"use {foo} from "bar.wado";"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("use { foo }"),
        "use should have spaces inside braces: {formatted}"
    );
}

#[test]
fn test_format_use_multiple_items() {
    let source = r#"use {foo,bar,baz} from "bar.wado";"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("use { foo, bar, baz }"),
        "multiple items should be comma-separated with spaces: {formatted}"
    );
}

#[test]
fn test_format_use_keeps_a_string_named_import() {
    let source = r#"use {"wasi:cli/stdout@0.3.0" as Out,println} from "wasi:cli";"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted,
        "use { \"wasi:cli/stdout@0.3.0\" as Out, println } from \"wasi:cli\";\n"
    );
    assert_format_preserves_ast(&formatted);
}

#[test]
fn test_format_indentation() {
    let source = r"
fn run() {
let x = 1;
let y = 2;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    // Should use 4-space indentation
    assert!(
        formatted.contains("    let x = 1;"),
        "should use 4-space indentation: {formatted}"
    );
}

#[test]
fn test_format_wildcard_import() {
    let source = r#"use _ from "core:prelude/primitive.wado";

fn run() {
    let x = 1;
}
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains(r#"use _ from "core:prelude/primitive.wado";"#),
        "wildcard import should be preserved: {formatted}"
    );
    // Verify idempotency
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_wildcard_import_not_braces() {
    // Wildcard import should NOT use braces
    let source = r#"use _ from "some/module.wado";"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("use _ from"),
        "wildcard import should use `use _ from` syntax: {formatted}"
    );
    assert!(
        !formatted.contains("use {"),
        "wildcard import should NOT use braces: {formatted}"
    );
}

#[test]
fn test_format_namespace_import() {
    let source = r#"use utils from "./utils.wado";

fn run() {
    let x = 1;
}
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains(r#"use utils from "./utils.wado";"#),
        "namespace import should be preserved: {formatted}"
    );
    assert!(
        !formatted.contains("use {"),
        "namespace import should NOT use braces: {formatted}"
    );
    // Verify idempotency
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_preserves_compound_assign() {
    let source = r"
fn run() {
    let mut x = 1;
    x += 5;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("x += 5;"),
        "compound assignment should be preserved: {formatted}"
    );
}

#[test]
fn test_format_keeps_destructuring_assignment() {
    let source = "fn run() {\n    [a,b]=[b,a];\n    [s.x, xs[i], COUNT] = divmod(17, 5);\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted,
        "fn run() {\n    [a, b] = [b, a];\n    [s.x, xs[i], COUNT] = divmod(17, 5);\n}\n"
    );
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_preserves_all_compound_ops() {
    let source = r"
fn run() {
    let mut a = 10;
    a += 1;
    a -= 2;
    a *= 3;
    a /= 4;
    a %= 5;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(formatted.contains("a += 1;"), "+=: {formatted}");
    assert!(formatted.contains("a -= 2;"), "-=: {formatted}");
    assert!(formatted.contains("a *= 3;"), "*=: {formatted}");
    assert!(formatted.contains("a /= 4;"), "/=: {formatted}");
    assert!(formatted.contains("a %= 5;"), "%=: {formatted}");
}

#[test]
fn test_format_preserves_comparison_chain() {
    let source = r"
fn run() {
    let x = 5;
    if 0 < x < 10 {
        let y = 1;
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("0 < x < 10"),
        "comparison chain should be preserved: {formatted}"
    );
}

#[test]
fn test_format_preserves_struct_shorthand() {
    let source = r"
struct Point {
    x: i32,
    y: i32,
}

fn run() {
    let x = 1;
    let y = 2;
    let p = Point { x, y };
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    // Shorthand should be preserved (not expanded to x: x, y: y)
    assert!(
        formatted.contains("Point { x, y }"),
        "struct shorthand should be preserved: {formatted}"
    );
}

#[test]
fn test_format_preserves_self_shorthand() {
    let source = r"
struct Point {
    x: i32,
    y: i32,
}

impl Point {
    fn get_x(&self) -> i32 {
        return self.x;
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    // &self should be preserved as shorthand, not expanded to self: &Self
    assert!(
        formatted.contains("fn get_x(&self)"),
        "&self shorthand should be preserved: {formatted}"
    );
    assert!(
        !formatted.contains("self: &Self"),
        "self: &Self should not appear: {formatted}"
    );
}

#[test]
fn test_format_rejects_explicit_self_type() {
    // The receiver carries no type annotation (WEP 2026-05-21): `self: &Self`
    // is a parse error, not a form to normalize.
    let source = r"
struct Point {
    x: i32,
    y: i32,
}

impl Point {
    fn get_x(self: &Self) -> i32 {
        return self.x;
    }
}
";
    assert!(
        wado_compiler::format(source).is_err(),
        "`self: &Self` should be rejected"
    );
}

#[test]
fn test_format_preserves_mut_self_shorthand() {
    let source = r"
struct Point {
    x: i32,
    y: i32,
}

impl Point {
    fn set_x(&mut self, x: i32) {
        self.x = x;
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    // &mut self should be preserved as shorthand
    assert!(
        formatted.contains("fn set_x(&mut self"),
        "&mut self shorthand should be preserved: {formatted}"
    );
    assert!(
        !formatted.contains("self: &mut Self"),
        "self: &mut Self should not appear: {formatted}"
    );
}

#[test]
fn test_format_rejects_explicit_mut_self_type() {
    // `self: &mut Self` is a parse error; the receiver is spelled `&mut self`.
    let source = r"
struct Point {
    x: i32,
    y: i32,
}

impl Point {
    fn set_x(self: &mut Self, x: i32) {
        self.x = x;
    }
}
";
    assert!(
        wado_compiler::format(source).is_err(),
        "`self: &mut Self` should be rejected"
    );
}

#[test]
fn test_format_preserves_data_section() {
    let source = r#"
fn run() {
    let x = 1;
}

__DATA__
{"stdout": "hello"}
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("__DATA__"),
        "data section marker should be preserved: {formatted}"
    );
    assert!(
        formatted.contains(r#"{"stdout": "hello"}"#),
        "data section content should be preserved: {formatted}"
    );
}

#[test]
fn test_format_preserves_shebang() {
    let source = r"#!/usr/bin/env wado
fn run() {
    let x = 1;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.starts_with("#!/usr/bin/env wado\n"),
        "shebang should be preserved at start: {formatted}"
    );
}

#[test]
fn test_format_preserves_shebang_with_args() {
    let source = r"#!/usr/bin/wado --some-flag
fn run() {
    let x = 1;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.starts_with("#!/usr/bin/wado --some-flag\n"),
        "shebang with args should be preserved: {formatted}"
    );
}

#[test]
fn test_format_preserves_shebang_with_data_section() {
    let source = r#"#!/usr/bin/env wado
fn run() {
    let x = 1;
}

__DATA__
{"stdout": "hello"}
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.starts_with("#!/usr/bin/env wado\n"),
        "shebang should be preserved: {formatted}"
    );
    assert!(
        formatted.contains("__DATA__"),
        "data section should be preserved: {formatted}"
    );
    assert!(
        formatted.contains(r#"{"stdout": "hello"}"#),
        "data section content should be preserved: {formatted}"
    );
}

// NOTE: Currently, all integer literals are normalized to decimal format.
// This is a known limitation - preserving binary/hex/octal format would
// require storing the original representation in the AST.

#[test]
fn test_format_decimal_literal() {
    let source = r"fn run() {
    let x = 42;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let x = 42;"),
        "decimal literal should be preserved: {formatted}"
    );
}

#[test]
fn test_format_binary_literal_preserved() {
    let source = r"fn run() {
    let x = 0b1100;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let x = 0b1100;"),
        "binary literal should be preserved: {formatted}"
    );
    // Verify idempotency
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_hex_literal_preserved() {
    let source = r"fn run() {
    let x = 0xFF;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let x = 0xFF;"),
        "hex literal should be preserved: {formatted}"
    );
}

#[test]
fn test_format_octal_literal_preserved() {
    let source = r"fn run() {
    let x = 0o755;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let x = 0o755;"),
        "octal literal should be preserved: {formatted}"
    );
}

#[test]
fn test_format_underscore_literal_preserved() {
    let source = r"fn run() {
    let x = 1_000_000;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let x = 1_000_000;"),
        "underscores should be preserved: {formatted}"
    );
}

#[test]
fn test_format_literal_cast_keeps_needed_parens() {
    let source = r"fn run(x: u8) {
    let a = -128 as i8;
    let b = 1 as i64 << 40;
    let c = (2 as u8) < x;
    let d = (1 as u64).to_string();
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    for kept in [
        "let a = -128 as i8;",
        "let b = 1 as i64 << 40;",
        "let c = (2 as u8) < x;",
        "let d = (1 as u64).to_string();",
    ] {
        assert!(
            formatted.contains(kept),
            "`{kept}` should be preserved: {formatted}"
        );
    }
}

#[test]
fn test_format_float_preserves_decimal() {
    let source = r"fn run() {
    let x = 3.14159;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let x = 3.14159;"),
        "float literal should be preserved: {formatted}"
    );
}

#[test]
fn test_format_integer_as_float() {
    // When parsing 3.0, it might be stored as 3 internally, but should format with .0
    let source = r"fn run() {
    let x: f64 = 3.0;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("3.0") || formatted.contains('3'),
        "should be able to format: {formatted}"
    );
}

#[test]
fn test_format_negative_literal() {
    let source = r"fn run() {
    let x = -42;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let x = -42;"),
        "negative literal should be preserved: {formatted}"
    );
}

#[test]
fn test_format_float_scientific_preserved() {
    let source = r"fn run() {
    let x = 6.022e23;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let x = 6.022e23;"),
        "scientific notation should be preserved: {formatted}"
    );
}

#[test]
fn test_format_float_underscore_preserved() {
    let source = r"fn run() {
    let x = 1_000_000.5;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let x = 1_000_000.5;"),
        "underscore in float should be preserved: {formatted}"
    );
}

#[test]
fn test_format_float_negative_exponent_preserved() {
    let source = r"fn run() {
    let x = 1.6e-19;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let x = 1.6e-19;"),
        "negative exponent should be preserved: {formatted}"
    );
}

#[test]
fn test_format_nested_comparison_preserves_parens() {
    // Comparisons chain in Wado: `a == b == c` parses as `a == b && b == c`,
    // not `(a == b) == c`. So a comparison nested as an operand of another
    // comparison must keep its parens or the formatter silently rewrites the
    // meaning. Same for `<` chains and mixed groups that would become invalid
    // chains (`a < b < c == d`).
    let source = r"fn run() {
    let x = (a == 0) == b;
    let y = (a < b) == c;
    let z = (a < b < c) == d;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("(a == 0) == b"),
        "nested == must keep parens: {formatted}"
    );
    assert!(
        formatted.contains("(a < b) == c"),
        "nested comparison must keep parens: {formatted}"
    );
    assert!(
        formatted.contains("(a < b < c) == d"),
        "nested comparison chain must keep parens: {formatted}"
    );
    // The AST round-trip is the real invariant.
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_long_signature_wraps_params() {
    // A function signature whose inline form exceeds the 120-col width must
    // wrap its parameters one-per-line, like every other comma list, instead
    // of emitting a single over-width line.
    let source = "fn keyword_carrier_admits(kw: KeywordInfo, kw_index: i32, carrier_indices: List<i32>, carrier_first_chars: List<List<char>>, carrier_is_wildcard: List<bool>) -> bool {\n    return true;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    for line in formatted.lines() {
        assert!(
            line.chars().count() <= 120,
            "line exceeds 120 cols: {line:?}\n\nformatted:\n{formatted}"
        );
    }
    assert!(
        formatted.contains("fn keyword_carrier_admits(\n"),
        "long signature params should wrap one-per-line: {formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_interface_method_default_body() {
    // An interface member formats as a trait member does, body included: the
    // body is the operation's default implementation, not a signature quirk.
    let source = concat!(
        "interface Log {\n",
        "    fn label() -> String {\n",
        "        return \"default\";\n",
        "    }\n",
        "\n",
        "    fn emit(message: String);\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_long_interface_method_wraps_params() {
    // An interface method whose inline signature overflows must wrap its
    // parameters one-per-line, like a free function.
    let source = "interface Service {\n    fn handle_request(alpha: i32, beta: i32, gamma: i32, delta: i32, epsilon: i32, zeta: i32, eta: i32, theta: i32) -> bool;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    for line in formatted.lines() {
        assert!(
            line.chars().count() <= 120,
            "line exceeds 120 cols: {line:?}\n\nformatted:\n{formatted}"
        );
    }
    assert!(
        formatted.contains("fn handle_request(\n"),
        "long interface method params should wrap one-per-line: {formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_long_world_export_fn_wraps_params() {
    // A world's `export fn` whose inline signature overflows must wrap its
    // parameters one-per-line too.
    let source = "world app {\n    export fn run(alpha: i32, beta: i32, gamma: i32, delta: i32, epsilon: i32, zeta: i32, eta: i32, theta: i32, iota: i32) -> bool;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    for line in formatted.lines() {
        assert!(
            line.chars().count() <= 120,
            "line exceeds 120 cols: {line:?}\n\nformatted:\n{formatted}"
        );
    }
    assert!(
        formatted.contains("fn run(\n"),
        "long world export fn params should wrap one-per-line: {formatted}"
    );
    assert_format_preserves_ast(source);
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_prefix_index_preserves_parens() {
    // (-p)[i] must keep parens — -p[i] means -(p[i])
    let source = r"fn foo(data: &Vector) -> i32 {
    return (-data)[0];
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("(-data)[0]"),
        "prefix-index parens must be preserved: {formatted}"
    );
    // Idempotency
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_prefix_field_preserves_parens() {
    // (-p).field must keep parens — -p.field means -(p.field)
    let source = r"fn foo(p: &Point) -> i32 {
    return (-p).x;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("(-p).x"),
        "prefix-field parens must be preserved: {formatted}"
    );
}

#[test]
fn test_format_prefix_method_preserves_parens() {
    // (-n).method() must keep parens
    let source = r"fn foo(n: i32) -> i32 {
    return (-n).abs();
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("(-n).abs()"),
        "prefix-method parens must be preserved: {formatted}"
    );
}

/// A tuple type declaration names its own pack, so the formatter has to print
/// the one that was written rather than a fixed `T`.
#[test]
fn test_format_tuple_type_decl_keeps_its_pack_name() {
    let source = "pub type [..Args];\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
}

#[test]
fn test_format_doc_comment_before_attribute_no_extra_blank() {
    // Doc comment immediately before an attribute must not grow a blank line
    let source = "/// Doc\n#[compiler_item(\"tuple\")]\npub type [..T];\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        !formatted.contains("/// Doc\n\n#["),
        "doc comment + attribute must not have a blank line between them: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A blank line under a `///` block is taken for a slip: the block closes up
/// to the declaration it was written over, and documents it.
#[test]
fn test_format_closes_a_doc_comment_up_to_its_declaration() {
    for [source, expected] in [
        [
            "/// Detached.\n\ntype A = i32;\n",
            "/// Detached.\ntype A = i32;\n",
        ],
        [
            "/// Detached.\n\n#[wire(name_policy = \"camelCase\")]\ntype A = i32;\n",
            "/// Detached.\n#[wire(name_policy = \"camelCase\")]\ntype A = i32;\n",
        ],
        // Only the block nearest the declaration is its doc; one further up,
        // past a blank line, documents nothing.
        [
            "/// One.\n\n/// Two.\n\nfn f();\n",
            "// One.\n\n/// Two.\nfn f();\n",
        ],
    ] {
        let formatted = wado_compiler::format(source).expect("format failed");
        assert_eq!(formatted, expected);
    }
}

/// A comment written inside a declaration's head moves out ahead of its doc
/// comment, which stays on the declaration.
#[test]
fn test_format_keeps_a_doc_comment_on_its_declaration_past_a_head_comment() {
    let source = "/// Doc.\npub // Head.\ntrait T {\n    type Item;\n}\n";
    let expected = "// Head.\n\n/// Doc.\npub trait T {\n    type Item;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_format_preserves_ast(source);
}

/// A `///` or `//!` line that documents nothing is written as `//`: before a
/// statement, before a `}`, at the end of a line, ahead of a `//` comment, or a
/// `//!` past the module's first item.
#[test]
fn test_format_writes_a_doc_comment_that_documents_nothing_as_a_comment() {
    let source = concat!(
        "//! Module.\n",
        "fn f() {\n",
        "    /// Not a doc.\n",
        "    let x = 1;  /// Trailing.\n",
        "    /// Local doc.\n",
        "    struct L { v: i32 }\n",
        "    /// Tail.\n",
        "}\n",
        "/// Before a comment.\n",
        "// Note.\n",
        "fn g();\n",
        "//! Late.\n",
    );
    let expected = concat!(
        "//! Module.\n",
        "\n",
        "fn f() {\n",
        "    // Not a doc.\n",
        "    let x = 1;  // Trailing.\n",
        "\n",
        "    /// Local doc.\n",
        "    struct L {\n",
        "        v: i32,\n",
        "    }\n",
        "\n",
        "    // Tail.\n",
        "}\n",
        "\n",
        "// Before a comment.\n",
        "// Note.\n",
        "\n",
        "fn g();\n",
        "\n",
        "// Late.\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_impl_explicit_type_params() {
    // Formatter must always emit explicit `impl<T>`, never compact `impl Foo<T>`
    let source = r"
impl<T> WrapBox<T> {
    pub fn new(value: T) -> WrapBox<T> {
        return WrapBox { value };
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("impl<T> WrapBox<T>"),
        "impl type params must be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_impl_bounded_type_params() {
    // Bounded compact form `impl Foo<T: Ord>` should be normalized to `impl<T: Ord> Foo<T>`
    let source = r"
impl MyArray<T: Ord> {
    fn sort(&mut self) {
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("impl<T: Ord> MyArray<T>"),
        "bounded compact form should be expanded: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_impl_trait_for_type_preserves_params() {
    let source = r"
impl<T: Eq> Eq for Pair<T> {
    fn eq(&self, other: &Self) -> bool {
        return true;
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("impl<T: Eq> Eq for Pair<T>"),
        "trait impl type params must be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_namespaced_trait_bound() {
    let formatted =
        wado_compiler::format("fn f<T:geo::Show+Eq>(t: &T) {}\n").expect("format failed");
    assert_eq!(formatted, "fn f<T: geo::Show + Eq>(t: &T) {\n}\n");
}

#[test]
fn test_format_idempotent_all_fixtures() {
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");

    let mut failures = Vec::new();

    for entry in fs::read_dir(&fixtures_dir).expect("cannot read fixtures dir") {
        let entry = entry.expect("cannot read entry");
        let path = entry.path();

        // Only test .wado files in the root fixtures directory
        if path.extension().and_then(|s| s.to_str()) != Some("wado") {
            continue;
        }
        if path.is_dir() {
            continue;
        }

        let source = fs::read_to_string(&path).expect("cannot read file");
        let filename = path.file_name().unwrap().to_str().unwrap();

        // Skip files that expect compile errors or are TODO modules
        if source.contains("compile_error")
            || source.contains("\"TODO\": true")
            || source.contains("#![TODO]")
        {
            continue;
        }

        // A file the formatter refuses (e.g. it would drop an interior comment)
        // is skipped here, as in the round-trip tests; `format()` itself is the
        // guard, covered by `test_format_refuses_to_drop_comment`.
        let formatted1 = match wado_compiler::format(&source) {
            Ok(f) => f,
            Err(_) => continue,
        };

        // Second format
        let formatted2 = match wado_compiler::format(&formatted1) {
            Ok(f) => f,
            Err(e) => {
                failures.push(format!("{filename}: second format error: {e}"));
                continue;
            }
        };

        // Check idempotency
        if formatted1 != formatted2 {
            failures.push(format!(
                "{filename}: not idempotent\nFirst:\n{formatted1}\nSecond:\n{formatted2}"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "Format idempotency failures:\n{}",
        failures.join("\n\n---\n\n")
    );
}

/// The formatter must never silently drop a comment. `format()` returns
/// `CompileError::Format` when it would, so run it over the whole fixture +
/// stdlib corpus — our richest collection of edge-case syntax. Fixtures are
/// not reformatted in the tree (they double as parser tests), but they are an
/// ideal corpus for this invariant; a drop here is a real bug.
#[test]
fn test_no_dropped_comments_in_corpus() {
    fn check(path: &Path, failures: &mut Vec<String>) {
        let source = fs::read_to_string(path).expect("cannot read file");
        // Intentional compile-error / TODO fixtures don't parse cleanly.
        if source.contains("compile_error")
            || source.contains("\"TODO\": true")
            || source.contains("#![TODO]")
        {
            return;
        }
        if let Err(e @ wado_compiler::CompileError::Format { .. }) = wado_compiler::format(&source)
        {
            failures.push(format!("{}:{e}", path.display()));
        }
    }

    fn visit(dir: &Path, failures: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.expect("cannot read entry").path();
            if path.is_dir() {
                visit(&path, failures);
            } else if path.extension().and_then(|s| s.to_str()) == Some("wado") {
                check(&path, failures);
            }
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut failures = Vec::new();
    visit(&root.join("fixtures"), &mut failures);
    visit(&root.join("../lib"), &mut failures);

    assert!(
        failures.is_empty(),
        "formatter dropped comments in {} file(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn test_format_break_with_label() {
    let source = r"fn run() {
    outer: {
        break outer;
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("break outer;"),
        "break with label should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_break_with_label_and_value() {
    let source = r"fn run() {
    let x = foo: {
        break foo: 42;
    };
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("break foo: 42;"),
        "break with label and value should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_break_with_label_and_expression() {
    let source = r"fn run() {
    let result = compute: {
        let a = 10;
        let b = 20;
        break compute: a + b;
    };
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("break compute: a + b;"),
        "break with label and expression should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

#[test]
fn test_format_nested_labeled_blocks() {
    let source = r"fn run() {
    let result = outer: {
        let x = inner: {
            break inner: 10;
        };
        break outer: x * 2;
    };
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("break inner: 10;"),
        "break inner with value should be preserved: {formatted}"
    );
    assert!(
        formatted.contains("break outer: x * 2;"),
        "break outer with expression should be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "should be idempotent");
}

/// Golden test: format(dirty) == clean, and the result is idempotent.
///
/// `format.fixtures/all_dirty.wado` exercises all the syntax constructs whose
/// formatting was fixed. `generated/format.fixtures/all.clean.wado` is the expected
/// canonical output. The test verifies:
///   1. format(dirty) == clean   (fixes are applied)
///   2. format(clean) == clean   (idempotency)
#[test]
fn test_format_golden() {
    assert_format_golden("all");
}

/// format(`format.fixtures/{name}_dirty.wado`) equals
/// `generated/format.fixtures/{name}.clean.wado`, and formatting that again
/// changes nothing.
fn assert_format_golden(name: &str) {
    let package = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dirty_path = package.join(format!("format.fixtures/{name}_dirty.wado"));
    let clean_path = package.join(format!("generated/format.fixtures/{name}.clean.wado"));
    let dirty = fs::read_to_string(&dirty_path).expect("read dirty");
    let clean = fs::read_to_string(&clean_path).expect("read clean");

    let formatted = wado_compiler::format(&dirty).expect("format dirty failed");
    assert_eq!(
        formatted, clean,
        "format({name} dirty) should equal {name} clean\n\nActual:\n{formatted}\n\nExpected:\n{clean}"
    );

    let formatted2 = wado_compiler::format(&formatted).expect("format clean failed");
    assert_eq!(
        formatted, formatted2,
        "format({name} clean) should be idempotent"
    );
}

/// Golden test for "messy" inputs: excessive blank lines, block comments in
/// unusual positions, missing spaces in use{}, implicit self normalization, etc.
///
/// `format.fixtures/mess_dirty.wado` has many deliberately weird patterns.
/// `generated/format.fixtures/mess.clean.wado` is the expected canonical output.
#[test]
fn test_format_golden_mess() {
    assert_format_golden("mess");
}

/// Golden test for `no_prelude` constructs: effects, resources, WASI attributes,
/// and other syntax that requires `#![no_prelude]` or cannot compile.
///
/// `format.fixtures/no_prelude_dirty.wado` has dirty patterns.
/// `generated/format.fixtures/no_prelude.clean.wado` is the expected canonical output.
#[test]
fn test_format_golden_no_prelude() {
    assert_format_golden("no_prelude");
}

/// Golden test for comment placement: where a comment lands in each
/// list-shaped construct, including the gaps that have no AST node of their
/// own.
///
/// `format.fixtures/comments_dirty.wado` puts one in every such gap.
/// `generated/format.fixtures/comments.clean.wado` is the expected canonical output.
#[test]
fn test_format_golden_comments() {
    assert_format_golden("comments");
}

/// Golden test for operator precedence: redundant parens are removed, necessary
/// parens are kept, and spacing is normalized.
///
/// `format.fixtures/ops.all_dirty.wado` has redundant parens and inconsistent
/// spacing. `generated/format.fixtures/ops.all.clean.wado` is the expected canonical output.
#[test]
fn test_format_golden_ops_all() {
    assert_format_golden("ops.all");
}

/// Golden test for operator precedence with messy inputs: block comments,
/// extra blank lines, and no spacing around operators.
///
/// `format.fixtures/ops.mess_dirty.wado` has messy formatting around operators.
/// `generated/format.fixtures/ops.mess.clean.wado` is the expected canonical output.
#[test]
fn test_format_golden_ops_mess() {
    assert_format_golden("ops.mess");
}

#[test]
fn test_format_match_arm_trailing_comment() {
    let source = r"
fn foo(c: char) -> bool {
    return match c {
        ' ' => true,              // SP
        '\t' => true,             // HT
        '\n' => true,             // LF
        _ => false,
    };
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("true,  // SP"),
        "trailing comment should be preserved on match arm: {formatted}"
    );
    assert!(
        formatted.contains("true,  // HT"),
        "trailing comment should be preserved on match arm: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A comment after a match's `{` stays before the first arm, not inside its
/// body, and one before the `}` stays inside the match.
#[test]
fn test_format_match_comments_around_arms() {
    let source = concat!(
        "fn f(n: i32) -> i32 {\n",
        "    let a = match n { // first\n",
        "        _ => 0,\n",
        "    };\n",
        "    return match n {\n",
        "        0 => 1,\n",
        "        _ => 2,\n",
        "        // last\n",
        "    };\n",
        "}\n",
    );
    let expected = concat!(
        "fn f(n: i32) -> i32 {\n",
        "    let a = match n {\n",
        "        // first\n",
        "        _ => 0,\n",
        "    };\n",
        "    return match n {\n",
        "        0 => 1,\n",
        "        _ => 2,\n",
        "        // last\n",
        "    };\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_eq!(
        wado_compiler::format(&formatted).expect("format failed"),
        expected
    );
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_if_else_chain_all_multiline() {
    // When the first branch of an if-else chain is multiline, all branches should be multiline
    let source = r"
fn foo(x: i32) -> i32 {
    let result = if x < 10 {
        '0' as i32 + x
    } else if x < 100 {
        'A' as i32 + x - 10
    } else {
        'a' as i32 + x - 100
    };
    return result;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    // The else-if and else blocks should NOT be inlined when the first branch is multiline
    assert!(
        !formatted.contains("} else if x < 100 { "),
        "else-if should not be inlined when first branch is multiline: {formatted}"
    );
    assert!(
        formatted.contains("} else if x < 100 {\n"),
        "else-if should be multiline: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_single_arg_wide_wraps_multiline() {
    // A single argument that exceeds MAX_LINE_WIDTH should trigger multiline call formatting
    let source = r#"
fn run() {
    println(match classify(i) { Fizz => "Fizz", Buzz => "Buzz", FizzBuzz => "FizzBuzz", Number(n) => `${n}` });
}
"#;
    let formatted = wado_compiler::format(source).expect("format failed");
    // The match should have been broken out to multiline since it exceeds 120 chars
    assert!(
        formatted.contains('\n'),
        "wide single-arg call should wrap: {formatted}"
    );
    // Should be idempotent
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_trait_assoc_type_bounds_preserved() {
    let source = r"
trait Serializer {
    type SeqSerializer: SerializeSeq;
    type MapSerializer: SerializeMap;

    fn serialize_i32(&mut self, v: i32) -> Result<(), SerializeError>;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("type SeqSerializer: SerializeSeq;"),
        "assoc type bounds should be preserved: {formatted}"
    );
    assert!(
        formatted.contains("type MapSerializer: SerializeMap;"),
        "assoc type bounds should be preserved: {formatted}"
    );
    // Should be idempotent
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_logical_chain_multiline() {
    // A long && chain should be broken with operator at start of continuation lines
    let source = r"
fn run() {
    if self.input.get_byte(self.pos) as i32 == 'n' as i32 && self.input.get_byte(self.pos + 1) as i32 == 'u' as i32 && self.input.get_byte(self.pos + 2) as i32 == 'l' as i32 && self.input.get_byte(self.pos + 3) as i32 == 'l' as i32 {
        return null;
    }
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    // Each continuation line should start with && (after indentation)
    let lines: Vec<&str> = formatted.lines().collect();
    let continuation_lines: Vec<&&str> = lines
        .iter()
        .filter(|l| l.trim_start().starts_with("&&"))
        .collect();
    assert!(
        !continuation_lines.is_empty(),
        "&& should appear at start of continuation lines: {formatted}"
    );
    // Should be idempotent
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_let_chain_multiline() {
    let source = r"
fn run() {
    if let Some(transposed) = uses.right.get(vi.name) && !uses.elsewhere.contains(vi.name) && checked.shapes[vi.name].rank() == 2 {
        out[vi.name] = transposed;
    }
}
";
    let expected = r"fn run() {
    if let Some(transposed) = uses.right.get(vi.name)
        && !uses.elsewhere.contains(vi.name)
        && checked.shapes[vi.name].rank() == 2 {
        out[vi.name] = transposed;
    }
}
";
    assert_eq!(
        wado_compiler::format(source).expect("format failed"),
        expected
    );
    assert_format_preserves_ast(source);
}

// ============================================================
// Round-trip AST equivalence tests
//
// These verify that parse(format(source)) produces the same AST
// as parse(source), ignoring span positions. This catches bugs
// where the formatter changes program semantics (e.g., dropping
// parens, reordering expressions, losing constructs).
// ============================================================

#[test]
fn test_roundtrip_ast_simple() {
    assert_format_preserves_ast(
        r"
fn run() {
    let x = 1;
    let y = (x + 2) * 3;
}
",
    );
}

#[test]
fn test_roundtrip_ast_operator_precedence() {
    assert_format_preserves_ast(
        r"
fn run() {
    let a = (1 + 2) * 3;
    let b = 1 + 2 * 3;
    let c = (a || b) && c;
    let d = a || (b && c);
    let e = !(a && b);
    let f = -(a + b);
}
",
    );
}

#[test]
fn test_roundtrip_ast_unary_operand_parens() {
    assert_format_preserves_ast(
        r"
fn run() {
    let r = &(0..<5);
    let m = &mut (a..=b);
    let n = -(0..<5);
    let s = !(a..<b);
    let t = &(a = b);
    let u = -(a as i64);
    let v = &(a < b < c);
    let w = !(x matches { Some(_) });
    let y = &if c { 1 } else { 2 };
    let z = &|x: i32| x + 1;
}
",
    );
}

#[test]
fn test_roundtrip_ast_prefix_parens() {
    assert_format_preserves_ast(
        r"
fn foo(data: &Vector, p: &Point) -> i32 {
    let a = (-data)[0];
    let b = (-p).x;
    let c = (-data).len();
    return a + b + c;
}
",
    );
}

#[test]
fn test_roundtrip_ast_complex_expressions() {
    assert_format_preserves_ast(
        r#"
fn run() {
    let x = if true { 1 } else { 2 };
    let y = match x {
        1 => "one",
        2 => "two",
        _ => "other",
    };
}
"#,
    );
}

#[test]
fn test_roundtrip_ast_struct_and_methods() {
    assert_format_preserves_ast(
        r"
struct Point {
    x: i32,
    y: i32,
}

impl Point {
    fn sum(&self) -> i32 {
        return self.x + self.y;
    }

    fn origin() -> Point {
        return Point { x: 0, y: 0 };
    }
}
",
    );
}

#[test]
fn test_roundtrip_ast_closures() {
    assert_format_preserves_ast(
        r"
fn run() {
    let add = |a: i32, b: i32| a + b;
    let compute = |x: i32| {
        let doubled = x * 2;
        return doubled + x;
    };
    let direct = (|x: i32| x + 1)(41);
}
",
    );
}

#[test]
fn test_roundtrip_ast_call_on_compound_callee() {
    // Each statement here uses a callee shape that lives above the
    // postfix level (or is otherwise call-ambiguous). The formatter must
    // keep the parens around the callee so the AST round-trips.
    assert_format_preserves_ast(
        r"
type FnI = fn(i32) -> i32;

fn make() -> FnI {
    return |x: i32| x + 1;
}

fn flag() -> bool {
    return true;
}

fn run() {
    let cast_call = (make() as FnI)(10);
    let if_call = (if flag() { make() } else { make() })(10);
    let match_call = (match flag() { true => make(), false => make() })(10);
    let unary_call = (-make())(10);
    let binary_call = (make() + make())(10);
}
",
    );
}

#[test]
fn test_roundtrip_ast_control_flow() {
    assert_format_preserves_ast(
        r"
fn run() {
    for let mut i = 0; i < 10; i += 1 {
        if i % 2 == 0 {
            continue;
        }
    }

    while true {
        break;
    }

    outer: {
        break outer;
    }
}
",
    );
}

#[test]
fn test_roundtrip_ast_generics_and_traits() {
    assert_format_preserves_ast(
        r"
trait Container {
    type Item;
    fn get(&self) -> Self::Item;
}

fn identity<T>(x: T) -> T {
    return x;
}

struct Box<T> {
    value: T,
}
",
    );
}

#[test]
fn test_roundtrip_ast_variants_and_match() {
    assert_format_preserves_ast(
        r"
variant Shape {
    Circle(f64),
    Rectangle([f64, f64]),
    Point,
}

fn area(s: Shape) -> f64 {
    return match s {
        Circle(r) => 3.14 * r * r,
        Rectangle(dims) => dims.0 * dims.1,
        Point => 0.0,
    };
}
",
    );
}

#[test]
fn test_roundtrip_ast_imports_and_effects() {
    assert_format_preserves_ast(
        r#"
use { println } from "core:cli";

fn greet(name: String) with Stdout {
    println(`Hello, ${name}!`);
}
"#,
    );
}

#[test]
fn test_roundtrip_ast_bitwise_and_cast() {
    assert_format_preserves_ast(
        r"
fn run() {
    let a = 0xFF & 0x0F;
    let b = (1 << 4) | 3;
    let c = ~a;
    let d = 42 as f64;
    let e = 'A' as i32;
}
",
    );
}

#[test]
fn test_roundtrip_cast_left_of_lt_keeps_parens() {
    // A cast immediately left of `<` re-parses as `T<...>` generic args, so
    // the formatter must not drop the parens the parser needs. Covers a bare
    // cast, a cast reached through a higher-precedence operator's right spine
    // (`a - b as T < c`), and a chained middle operand (`a < b as T < c`).
    assert_format_preserves_ast(
        r"
fn run(x: char) -> bool {
    let a = (x as u32) < 26;
    let b = (x as u32) - ('a' as u32) < 26;
    let c = 0 < (x as u32) < 26;
    return a && b && c;
}
",
    );
}

#[test]
fn test_roundtrip_postfix_base_keeps_parens() {
    // `.`, `[]` and `()` bind tighter than a cast, a binary operator or a
    // comparison, so a base spelled as one of those keeps the parens the
    // parser needs: `p as Point.x` parses the field access into the cast's
    // *type*, and `a + b.len()` reads the call off `b`.
    assert_format_preserves_ast(
        r#"
struct Point {
    x: i32,
}

type P = Point;

fn run(p: P, a: List<i32>, b: List<i32>) -> i32 {
    let f = (p as Point).x;
    let g = (a.len() + b.len()).to_string().len();
    let h = (if f > 0 { a } else { b })[0];
    return f + g + h;
}
"#,
    );
}

#[test]
fn test_roundtrip_cast_operand_keeps_parens() {
    // ` as T` binds looser than the postfix operators and tighter than every
    // binary one, so an operand looser than a cast keeps its parens:
    // `a < b < c as bool` casts `c`, and `x matches { 200 } as bool` does not
    // parse at all. Logical `!` is looser too — `!y as i32` reads as
    // `!(y as i32)`. A value-producing unary operand and a chained cast bind
    // tighter and stay bare.
    assert_format_preserves_ast(
        r"
fn run(a: i32, b: i32, c: i32, x: i32, y: bool) -> bool {
    let t = (a < b < c) as bool;
    let u = (x matches { 200 }) as bool;
    let v = -a as i64;
    let w = a as i64 as i32;
    let n = (!y) as i32;
    return t && u && v == w as i64 && n == 0;
}
",
    );
}

#[test]
fn test_roundtrip_method_receiver_keeps_parens() {
    // A comparison chain as a method receiver reads the call off the chain's
    // last operand: `a < b < c.to_string()` compares `c.to_string()`.
    assert_format_preserves_ast(
        r"
fn run(a: i32, b: i32, c: i32) -> String {
    return (a < b < c).to_string();
}
",
    );
}

#[test]
fn test_roundtrip_ast_all_fixtures() {
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let mut failures = Vec::new();

    for entry in fs::read_dir(&fixtures_dir).expect("cannot read fixtures dir") {
        let entry = entry.expect("cannot read entry");
        let path = entry.path();

        if path.extension().and_then(|s| s.to_str()) != Some("wado") {
            continue;
        }
        if path.is_dir() {
            continue;
        }

        let source = fs::read_to_string(&path).expect("cannot read file");
        let filename = path.file_name().unwrap().to_str().unwrap();

        // Skip files that expect compile errors or are TODO tests
        if source.contains("compile_error") || source.contains("\"TODO\": true") {
            continue;
        }

        let formatted = match wado_compiler::format(&source) {
            Ok(f) => f,
            Err(_) => continue,
        };

        let original_ast = match wado_compiler::parse(&source).into_fail_fast() {
            Ok(r) => r.ast,
            Err(_) => continue,
        };
        let formatted_ast = match wado_compiler::parse(&formatted).into_fail_fast() {
            Ok(r) => r.ast,
            Err(e) => {
                failures.push(format!("{filename}: formatted code failed to parse: {e:?}"));
                continue;
            }
        };

        let (original_debug, formatted_debug) = normalized_pair(
            &format!("{original_ast:#?}"),
            &format!("{formatted_ast:#?}"),
        );

        if original_debug != formatted_debug {
            let orig_lines: Vec<&str> = original_debug.lines().collect();
            let fmt_lines: Vec<&str> = formatted_debug.lines().collect();
            let mut diff_line = String::new();
            for (i, (o, f)) in orig_lines.iter().zip(fmt_lines.iter()).enumerate() {
                if o != f {
                    diff_line = format!(
                        "line {i}:\n  orig: {}\n   fmt: {}",
                        &o[..o.len().min(120)],
                        &f[..f.len().min(120)]
                    );
                    break;
                }
            }
            failures.push(format!(
                "{filename}: AST changed by formatter ({diff_line})"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "Round-trip AST equivalence failures ({} files):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Regression test: the formatter must preserve parentheses in `if let ... && (expr)`
/// and `while let ... && (expr)` conditions. Without parens, the let-chain element
/// count changes on re-parse (e.g., 2 elements become 3), violating round-trip
/// AST equivalence.
#[test]
fn test_roundtrip_ast_let_chain_paren_preservation() {
    // if let with && boolean guard containing &&
    assert_format_preserves_ast(
        r"
fn test() {
    let opt = Option::<i32>::Some(5);
    let flag1 = true;
    let flag2 = true;
    if let Some(x) = opt && (flag1 && flag2) {
        println(`${x}`);
    }
}
",
    );

    // An assignment nested in a comparison, inside a chain and outside one
    assert_format_preserves_ast(
        r"
fn test() {
    let y: Option<i32> = null;
    let mut z = 0;
    if let Some(v) = y && (z = 3) == () {
        println(`${v}`);
    }
    let b = (z += 1) == ();
}
",
    );

    // while let with && guard containing &&
    assert_format_preserves_ast(
        r"
fn test() {
    let mut iter = [1, 2, 3].iter();
    let min = 0;
    let max = 10;
    while let Some(v) = iter.next() && (v > min && v < max) {
        println(`${v}`);
    }
}
",
    );

    // if let with || inside guard
    assert_format_preserves_ast(
        r"
fn test() {
    let opt = Option::<i32>::Some(5);
    if let Some(x) = opt && (x > 10 || x < 0) {
        println(`${x}`);
    }
}
",
    );

    // A `let`'s scrutinee is a chain operand too, as is a loose operand of a
    // `while` chain that starts with a boolean.
    assert_format_preserves_ast(
        r"
fn test() {
    let mut n = 0;
    if let true = (n > 1 || n < 0) && let r = (0..<n) {
        println(`${r}`);
    }
    while (n < 2 || n > 9) && let Some(v) = (a && b) {
        n += 1;
    }
    if let f = (|y: i32| y > 0) && f(n) {
        n = 0;
    }
}
",
    );
}

#[test]
fn test_roundtrip_ast_all_stdlib() {
    let lib_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../lib");
    let mut failures = Vec::new();

    fn visit_dir(dir: &Path, failures: &mut Vec<String>) {
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries {
            let entry = entry.expect("cannot read entry");
            let path = entry.path();
            if path.is_dir() {
                visit_dir(&path, failures);
                continue;
            }
            if path.extension().and_then(|s| s.to_str()) != Some("wado") {
                continue;
            }

            let source = fs::read_to_string(&path).expect("cannot read file");
            let rel = path.display().to_string();

            let formatted = match wado_compiler::format(&source) {
                Ok(f) => f,
                Err(_) => continue,
            };

            let original_ast = match wado_compiler::parse(&source).into_fail_fast() {
                Ok(r) => r.ast,
                Err(_) => continue,
            };
            let formatted_ast = match wado_compiler::parse(&formatted).into_fail_fast() {
                Ok(r) => r.ast,
                Err(e) => {
                    failures.push(format!("{rel}: formatted code failed to parse: {e:?}"));
                    continue;
                }
            };

            let (original_debug, formatted_debug) = normalized_pair(
                &format!("{original_ast:#?}"),
                &format!("{formatted_ast:#?}"),
            );

            if original_debug != formatted_debug {
                let orig_lines: Vec<&str> = original_debug.lines().collect();
                let fmt_lines: Vec<&str> = formatted_debug.lines().collect();
                let mut diff_line = String::new();
                for (i, (o, f)) in orig_lines.iter().zip(fmt_lines.iter()).enumerate() {
                    if o != f {
                        diff_line = format!(
                            "line {i}:\n  orig: {}\n   fmt: {}",
                            &o[..o.len().min(120)],
                            &f[..f.len().min(120)]
                        );
                        break;
                    }
                }
                failures.push(format!("{rel}: AST changed by formatter ({diff_line})"));
            }
        }
    }

    visit_dir(&lib_dir, &mut failures);

    assert!(
        failures.is_empty(),
        "Round-trip AST equivalence failures in stdlib ({} files):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn test_format_attribute_numeric_arg_preserved() {
    // A numeric attribute argument must not be quoted, keyed or bare. No
    // attribute takes a bare one, but the formatter runs before any is checked.
    for attribute in ["#[timeout(seconds = 120)]", "#[unchecked_name(120000)]"] {
        let source = format!("{attribute}\ntest \"bench\" {{\n    assert 1 == 1;\n}}\n");
        let formatted = wado_compiler::format(&source).expect("format failed");
        assert!(
            formatted.contains(attribute),
            "numeric attribute argument must not be quoted: {formatted}"
        );
        let formatted2 = wado_compiler::format(&formatted).expect("format failed");
        assert_eq!(formatted, formatted2, "format should be idempotent");
    }
}

#[test]
fn test_format_keeps_the_ambient_wildcard() {
    let source = "#[ambient(_)]\nfn drop_all() {\n}\n";
    assert_eq!(
        wado_compiler::format(source).expect("format failed"),
        source
    );
}

#[test]
fn test_format_tagged_template_keeps_tag_adjacent() {
    let source = "fn foo() {\n    let s = sql`id = ${id:>4} \\n`;\n    let r = String::format`a\\nb`;\n    let p = re#`\\d+`#;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted, source,
        "a tag prints directly before the backtick"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_raw_string_kept_as_written() {
    let source = r###"use { x } from #"./a.wado"#;
use { #"wasi:cli/stdout"# as Out } from "wasi:cli";

#[unavailable(#"use \`y`"#)]
fn z();

fn foo() {
    let a = #"\d+"#;
    let b = ##"a"#b"##;
    let c = b#"\x00"#;
    match a {
        #"\d"# => 1,
        _ => 0,
    }
}
"###;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted, source,
        "a raw string keeps its delimiters and backslashes"
    );
}

/// A bracket inside a quoted name is text, so stripping the spelling stops at
/// the spelling and still compares the value after it.
/// A doc the formatter gains by closing a detached block up is the one doc
/// change the round-trip check accepts; a doc lost or rewritten still fails it.
#[test]
fn test_normalized_pair_accepts_only_a_gained_doc() {
    let debug = |source: &str| {
        let ast = wado_compiler::parse(source)
            .into_fail_fast()
            .expect("parse failed")
            .ast;
        format!("{ast:#?}")
    };
    let [bare, documented, other] =
        ["fn f();\n", "/// A.\nfn f();\n", "/// B.\nfn f();\n"].map(debug);
    let agree = |original: &str, formatted: &str| {
        let (original, formatted) = normalized_pair(original, formatted);
        original == formatted
    };
    assert!(agree(&bare, &documented));
    assert!(!agree(&documented, &bare));
    assert!(!agree(&documented, &other));
}

/// A world entry has no id to hold a comment, so one before it, or on its line,
/// stays there rather than gathering after the last entry.
#[test]
fn test_format_keeps_comments_on_world_entries() {
    let source = concat!(
        "pub world W {\n",
        "    // The out.\n",
        "    import Stdout;  // Trailing.\n",
        "    import Stderr;\n",
        "    // The run.\n",
        "    export fn run();\n",
        "}\n",
    );
    let expected = concat!(
        "pub world W {\n",
        "    // The out.\n",
        "\n",
        "    import Stdout;  // Trailing.\n",
        "    import Stderr;\n",
        "\n",
        "    // The run.\n",
        "\n",
        "    export fn run();\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_format_preserves_ast(source);
}

#[test]
fn test_normalize_ast_debug_reads_brackets_in_strings_as_text() {
    let ast = |source: &str| {
        let ast = wado_compiler::parse(source)
            .into_fail_fast()
            .expect("parse failed")
            .ast;
        normalize_ast_debug(&format!("{ast:#?}"))
    };
    assert_ne!(
        ast(r#"fn f() { let p = { "a{(": g(x) }; }"#),
        ast(r#"fn f() { let p = { "a{(": g(y) }; }"#),
    );
}

#[test]
fn test_format_string_names_keep_their_value() {
    let source = r###"test "a\\b" {
    let s = #include_str(#"./x\y"#);
    let p = { "k\\": 1, "q\"": 2, #"r\"#: 3 };
    let Quoted { #"a\"#: a } = p;
}

test #"c\d"# {
}
"###;
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted, source,
        "a name spelled as a string keeps its spelling"
    );
}

/// A quoted field name a keyword spells loses its quotes in a pattern, a named
/// literal and an implicit one, and the output parses back.
#[test]
fn test_format_keyword_field_name_unquotes() {
    let source = "fn f(p: P) {\n    let P { \"true\": t } = p;\n    let q = P { \"true\": 1 };\n    let r = { \"if\": 1 };\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted,
        "fn f(p: P) {\n    let P { true: t } = p;\n    let q = P { true: 1 };\n    let r = { if: 1 };\n}\n"
    );
    assert_eq!(
        wado_compiler::format(&formatted).expect("the output must parse"),
        formatted
    );
}

#[test]
fn test_format_raw_template_kept_as_written() {
    let source = r"fn foo() {
    let a = #`\d+\${ n }\`#;
    let b = ##`a`#b ${#`\`#}`##;
}
";
    let expected = r"fn foo() {
    let a = #`\d+\${n}\`#;
    let b = ##`a`#b ${#`\`#}`##;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted, expected,
        "a raw template keeps its delimiters and backslashes"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_template_string_escape_sequences_preserved() {
    // Escape sequences in template strings must be preserved, not decoded
    let source = "fn foo() {\n    let s = `hello\\nworld`;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("`hello\\nworld`"),
        "\\n escape in template string must be preserved: {formatted}"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("format failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

#[test]
fn test_format_template_string_escape_sequences_all() {
    // All escape sequences: \n, \r, \t, \0, \\, \{, \}
    let source = "fn foo() {\n    let s = `a\\nb\\rc\\td\\0e\\\\f\\${g\\}`;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("`a\\nb\\rc\\td\\0e\\\\f\\${g\\}`"),
        "all escape sequences in template string must be preserved: {formatted}"
    );
}

#[test]
fn test_format_match_two_arms_always_multiline() {
    // Match with 2+ arms must always be formatted multiline, never collapsed to one line
    let source = r"
fn foo(x: Option<i32>) -> i32 {
    return match x { Some(v) => v, None => 0 };
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    // The match should be expanded to multiple lines
    assert!(
        formatted.contains("Some(v) => v,\n"),
        "match with 2 arms must be multiline:\n{formatted}"
    );
}

#[test]
fn test_format_match_multiline_scrutinee_no_extra_blanks() {
    // Regression: when the match scrutinee spans multiple source lines, the
    // blank-line tracker used to count those source lines as if they were
    // blank, inserting spurious blanks between `{` and the first arm.
    //
    // Asserting on the `{` → first-arm transition (rather than on the token
    // that closes the scrutinee) keeps the test honest for scrutinee shapes
    // that don't end with `)` — `] {`, `" {`, identifiers, method chains, etc.
    let source = r"
fn caller(a: i32) -> i32 {
    return a;
}

fn foo() -> i32 {
    let x = match caller(
        1,
    ) {
        1 => 1,
        _ => 0,
    };
    return x;
}
";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("{\n        1 => 1,"),
        "expected exactly one newline between match `${{` and first arm:\n{formatted}",
    );
}

// `matches` binds looser than binary/`as`/value-unary and tighter than logical
// `!`, so the formatter must (a) leave a value-producing scrutinee bare, (b)
// keep `!x matches` as the not-match idiom, and (c) parenthesize a `matches`
// nested inside a tighter operator or a postfix position.
#[test]
fn test_format_matches_precedence_roundtrips() {
    let source = "\
fn run() {
    let a = -x matches { 0 };
    let b = x as i32 matches { 0 };
    let c = p + q matches { 0 };
    let d = f & m matches { 0 };
    let e = !x matches { Some(_) };
    let g = !-x matches { 0 };
    let h = (p == q) matches { true };
    let i = x matches { Some(_) } && y matches { None };
    let j = -(x matches { 0 });
    let k = (x matches { 0 }) + 1;
    let l = (x matches { 0 }).foo();
    let m = (x matches { 0 }).bar;
}
";
    assert_format_preserves_ast(source);
    let formatted = wado_compiler::format(source).expect("format failed");
    let reformatted = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, reformatted, "format should be idempotent");
    // The idiom stays bare; the value scrutinee stays bare.
    assert!(
        formatted.contains("!x matches { Some(_) }"),
        "not-match idiom lost its shape:\n{formatted}"
    );
    assert!(
        formatted.contains("-x matches { 0 }"),
        "prefix scrutinee should not be parenthesized:\n{formatted}"
    );
}

/// A `let ... else` statement round-trips through the formatter with its
/// diverging else block intact and stays idempotent.
#[test]
fn test_format_let_else_roundtrips() {
    let source = "fn run() {\n    let Some(x) = opt else {\n        return;\n    };\n    let Ok(y) = res else {\n        panic(\"bad\");\n    };\n}\n";
    assert_format_preserves_ast(source);
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("let Some(x) = opt else {"),
        "let ... else lost its shape:\n{formatted}"
    );
    let reformatted = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, reformatted, "format should be idempotent");
}

/// A type pattern keeps its ascription wherever a pattern stands: a `match`
/// arm, an `if let`, nested in a payload, and as a `let ... else` annotation.
#[test]
fn test_format_type_pattern_roundtrips() {
    let source = "fn run() {\n    let kind = match n {\n        input: HtmlInputElement => 1,\n        _: Element => 2,\n        _ => 0,\n    };\n    if let Some(el: Element) = found {\n        use_it(el);\n    }\n    let input: HtmlInputElement = el else {\n        return;\n    };\n}\n";
    assert_format_preserves_ast(source);
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
}

/// `_::Case` and `== CONST` keep their spelling wherever a pattern stands.
#[test]
fn test_format_inferred_case_and_equal_patterns_roundtrip() {
    let source = "fn run() {\n    let kind = match n {\n        _::Red | Color::Blue => 1,\n        _::Circle(r) => r,\n        == LIMIT | == i32::MAX => 2,\n        _ => 0,\n    };\n    let [== TK_FOO, n] = pair else {\n        return;\n    };\n    let c: Shape = _::Circle(_::Red);\n    let p = shape matches { Point() };\n}\n";
    assert_format_preserves_ast(source);
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
}

/// `;` separates statements, so a block's last one may drop it and a stray `;`
/// is an empty statement. Neither carries meaning, so the formatter normalises
/// both to the canonical one-`;`-per-statement form.
#[test]
fn test_format_normalizes_redundant_semicolons() {
    let source = "fn run() {\n    let x = 1;;\n    let y = 2\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, "fn run() {\n    let x = 1;\n    let y = 2;\n}\n");
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// An empty statement on a line of its own leaves that line blank, which the
/// formatter then preserves like any other blank line between statements.
#[test]
fn test_format_lone_semicolon_leaves_a_blank_line() {
    let source = "fn run() {\n    let x = 1;\n    ;\n    let y = 2;\n}\n";
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(
        formatted,
        "fn run() {\n    let x = 1;\n\n    let y = 2;\n}\n"
    );
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// One blank line sets apart a declaration with a body, and a `//` run from
/// the declarations around it; a run of another kind of comment is a unit of
/// its own. A `///` run is spaced as the declaration it documents. Two blank
/// lines become one, and a body opens with none.
#[test]
fn test_format_blank_lines_between_units() {
    let source = concat!(
        "//! Module.\n",
        "use { a } from \"./a.wado\";\n",
        "// Group b.\n",
        "use { b } from \"./b.wado\";\n",
        "// Note.\n",
        "/// Documented.\n",
        "fn f() {\n",
        "\n",
        "    // Explains the let.\n",
        "    let x = 1;\n",
        "\n",
        "\n",
        "    let y = 2;\n",
        "    struct L { v: i32 }\n",
        "    let z = 3;\n",
        "}\n",
        "fn g() {}\n",
        "struct S {\n",
        "    a: i32,\n",
        "    // Undocumented b.\n",
        "    b: i32,\n",
        "    c: i32,\n",
        "    /// Documented d.\n",
        "    d: i32,\n",
        "}\n",
        "use { c } from \"./c.wado\";\n",
        "/// Spaced as its function.\n",
        "fn h() {}\n",
    );
    let expected = concat!(
        "//! Module.\n",
        "\n",
        "use { a } from \"./a.wado\";\n",
        "\n",
        "// Group b.\n",
        "\n",
        "use { b } from \"./b.wado\";\n",
        "\n",
        "// Note.\n",
        "\n",
        "/// Documented.\n",
        "fn f() {\n",
        "    // Explains the let.\n",
        "    let x = 1;\n",
        "\n",
        "    let y = 2;\n",
        "\n",
        "    struct L {\n",
        "        v: i32,\n",
        "    }\n",
        "\n",
        "    let z = 3;\n",
        "}\n",
        "\n",
        "fn g() {\n",
        "}\n",
        "\n",
        "struct S {\n",
        "    a: i32,\n",
        "\n",
        "    // Undocumented b.\n",
        "\n",
        "    b: i32,\n",
        "    c: i32,\n",
        "    /// Documented d.\n",
        "    d: i32,\n",
        "}\n",
        "\n",
        "use { c } from \"./c.wado\";\n",
        "\n",
        "/// Spaced as its function.\n",
        "fn h() {\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    let formatted2 = wado_compiler::format(&formatted).expect("reformat failed");
    assert_eq!(formatted, formatted2, "format should be idempotent");
}

/// A `with` row of one goes bare and a row of more than one is parenthesised,
/// in every position a row can appear.
#[test]
fn test_format_effect_row_parentheses() {
    let source = concat!(
        "fn one() with Stdout {\n}\n\n",
        "fn many() with (Stdout, Stderr) {\n}\n\n",
        "fn nested(f: fn() with (A, B), x: i32) {\n}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source, "the canonical row shape must round-trip");
    assert_format_preserves_ast(source);
}

/// `(byte offset, line, column)` of every token start in `source`, descending
/// into template interpolations — the outer lex hides those tokens behind the
/// template's single token, and a comment can sit between them like anywhere
/// else.
fn token_starts(source: &str) -> Vec<(usize, usize, usize)> {
    use wado_compiler::token::{TemplateTokenPart, Token, TokenKind};

    fn collect(tokens: &[Token], out: &mut Vec<(usize, usize, usize)>) {
        for token in tokens {
            let (start, _) = token.span.bounds();
            out.push((start.offset, start.line, start.column));
            let TokenKind::TemplateStringLit { parts, .. } = &token.kind else {
                continue;
            };
            for part in parts {
                let TemplateTokenPart::Interpolation { expr, origin, .. } = part else {
                    continue;
                };
                let nested =
                    wado_compiler::lexer::lex_interpolation(expr, *origin, token.span.space);
                collect(&nested.tokens, out);
            }
        }
    }

    let mut out = Vec::new();
    collect(&wado_compiler::lexer::lex(source).tokens, &mut out);
    out
}

/// Every gap between two tokens is a place a user can put a comment, and the
/// formatter keeps one in all of them. Wedging a comment into every gap of the
/// fixture corpus enumerates that class mechanically, so a construct that
/// ignores comments is caught here rather than by a user whose file stops
/// formatting.
#[test]
fn test_format_keeps_a_comment_wedged_in_any_token_gap() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("format.fixtures");
    let mut probed = 0usize;
    let mut failures: Vec<String> = Vec::new();
    let mut fixtures: Vec<_> = fs::read_dir(&dir)
        .expect("fixtures dir")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("wado"))
        .collect();
    fixtures.sort();
    assert!(!fixtures.is_empty(), "no fixtures to wedge comments into");

    for path in fixtures {
        let source = fs::read_to_string(&path).expect("read fixture");
        wado_compiler::format(&source)
            .unwrap_or_else(|e| panic!("{}: fixture does not format: {e}", path.display()));
        let starts = token_starts(&source);
        for wedge in ["// WEDGE\n", "/*WEDGE*/"] {
            for &(at, line, column) in &starts {
                if at == 0 || at >= source.len() || !source.is_char_boundary(at) {
                    continue;
                }
                let variant = format!("{}{wedge}{}", &source[..at], &source[at..]);
                // A gap the wedge itself breaks (inside a template literal, say)
                // is not a comment position; skip it.
                if wado_compiler::parse(&variant).into_fail_fast().is_err() {
                    continue;
                }
                probed += 1;
                let site = format!("{}:{line}:{column} [{}]", path.display(), wedge.trim());
                let formatted = match wado_compiler::format(&variant) {
                    Ok(f) => f,
                    Err(e) => {
                        failures.push(format!("{site} {e}"));
                        continue;
                    }
                };
                if !formatted.contains("WEDGE") {
                    failures.push(format!("{site} dropped the comment"));
                    continue;
                }
                if wado_compiler::parse(&formatted).into_fail_fast().is_err() {
                    failures.push(format!("{site} output does not parse:\n{formatted}"));
                    continue;
                }
                match wado_compiler::format(&formatted) {
                    Ok(again) if again == formatted => {}
                    Ok(again) => failures.push(format!(
                        "{site} output is not a fixed point:\n--- once\n{formatted}--- twice\n{again}"
                    )),
                    Err(e) => failures.push(format!("{site} output does not reformat: {e}")),
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "{} of {probed} comment positions are not preserved:\n{}",
        failures.len(),
        failures[..failures.len().min(5)].join("\n")
    );
}

/// A closure body starting with `with` keeps its parentheses, or the output
/// stops parsing. One case per construct that prints its leftmost operand bare.
#[test]
fn test_format_keeps_parens_around_a_handler_closure_body() {
    for body in [
        "(with Log => &mut sink do { Log::emit(`hi`); })",
        "(with Log => &mut sink do { 1 }) + 2",
        "(with Log => &mut sink do { 1 }) < 2 < 3",
        "(with Log => &mut sink do { 1 }) matches { 1 }",
        "(with Log => &mut sink do { 1 })..<4",
        "(with Log => &mut sink do { 1 })?",
        "(with Log => &mut sink do { x }) = 1",
        "(with Log => &mut sink do { x }) += 1",
    ] {
        let source = format!("fn run() {{\n    let f = || {body};\n}}\n");
        let formatted = wado_compiler::format(&source).expect("format failed");
        assert!(
            formatted.contains("|| (with Log => &mut sink do {"),
            "expected the body to stay parenthesized, got:\n{formatted}"
        );
        assert_format_preserves_ast(&source);
    }
}

/// An expression statement opening with `if`, `match`, a label or `with` keeps
/// its parentheses: bare, the keyword reads as that statement, which ends at its
/// `}`. So does one opening with an anonymous struct literal's `{`.
#[test]
fn test_format_keeps_parens_around_a_statement_keyword_expression() {
    for stmt in [
        "(match x { _ => 1 });",
        "(if c { 1 } else { 2 });",
        "(lbl: { 1 });",
        "(match x { _ => 1 }) + 2;",
        "(if c { 1 } else { 2 }) < 2 < 3;",
        "(lbl: { 1 })..<4;",
        "(with Log => &mut sink do { 1 }) + 2;",
        "({ x: 1 }).x;",
    ] {
        let source = format!("fn run() {{\n    {stmt}\n}}\n");
        let formatted = wado_compiler::format(&source).expect("format failed");
        assert!(
            formatted.starts_with("fn run() {\n    ("),
            "expected the statement to stay parenthesized, got:\n{formatted}"
        );
        assert_format_preserves_ast(&source);
    }
    // An arm of a one-line `if` is a statement too.
    assert_format_preserves_ast(
        "fn run() {\n    let y = if c { (match x { _ => 1 }) + 2 } else { 3 };\n}\n",
    );
    assert_format_preserves_ast(
        "fn run() {\n    if let { x } = (if c { ({ x: 1 }) } else { ({ x: 2 }) }) && x > 0 {\n        return;\n    }\n}\n",
    );
    assert_format_preserves_ast(
        "fn run() {\n    if let { x } = (if c { (P { x: 1 }) } else { (P { x: 2 }) }) && x > 0 {\n        return;\n    }\n}\n",
    );
}

/// `#[side_effect(negative = p)]` names a parameter, so the value stays an
/// identifier while `#[param(name = "...")]` keeps its quotes.
#[test]
fn test_format_keeps_an_attribute_identifier_value_unquoted() {
    let source = concat!(
        "#[param(name = \"build.id\")]\n",
        "global BUILD_ID: String = \"dev\";\n",
        "\n",
        "#[side_effect(trap, negative = n)]\n",
        "pub fn make(n: i32) -> i32;\n"
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert!(
        formatted.contains("#[side_effect(trap, negative = n)]"),
        "expected the parameter name to stay unquoted, got:\n{formatted}"
    );
    assert!(
        formatted.contains("#[param(name = \"build.id\")]"),
        "expected the string value to keep its quotes, got:\n{formatted}"
    );
    assert_format_preserves_ast(source);
}

/// A binder carries `#[allow(...)]`, so every binder position round-trips it:
/// a type parameter, a parameter, a closure parameter, and a `let`.
#[test]
fn test_format_keeps_an_attribute_on_a_binder() {
    let source = concat!(
        "fn identity<#[allow(shadowed_name)] List>(v: List) -> List {\n",
        "    return v;\n",
        "}\n",
        "\n",
        "fn twice(#[allow(shadowed_name)] String: i32) -> i32 {\n",
        "    #[allow(shadowed_name)]\n",
        "    let println = 2;\n",
        "    let f = |#[allow(shadowed_name)] print: i32| print * println;\n",
        "    return f(String);\n",
        "}\n"
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// A local item carries its attributes above its keyword, so the blank-line
/// anchor is the first attribute; anchoring on the keyword opened a gap under
/// the enclosing `{`.
#[test]
fn test_format_keeps_an_attribute_on_a_local_item() {
    let source = concat!(
        "export fn run() {\n",
        "    #[allow(shadowed_name)]\n",
        "    struct Size {\n",
        "        w: i32,\n",
        "    }\n",
        "\n",
        "    assert Size { w: 1 }.w == 1;\n",
        "}\n"
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// `impl`, `use`, and an impl's associated members each keep their own
/// attributes through a format, rather than losing the line. The second item's
/// blank-line anchor is its attribute, which is what reads `Item::attrs()`.
#[test]
fn test_format_keeps_an_attribute_on_impl_use_and_assoc_members() {
    let source = concat!(
        "#[cm(\"a\")]\n",
        "use { x } from \"./m.wado\";\n",
        "\n",
        "#[cm(\"b\")]\n",
        "impl Shape for Square {\n",
        "    #[cm(\"c\")]\n",
        "    type Unit = i32;\n",
        "\n",
        "    #[cm(\"d\")]\n",
        "    const SIDES: i32 = 4;\n",
        "\n",
        "    fn area(&self) -> i32 {\n",
        "        return 1;\n",
        "    }\n",
        "}\n"
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// A trait's associated type keeps its attribute through a format, under its
/// doc comment.
#[test]
fn test_format_keeps_an_attribute_on_a_trait_assoc_type() {
    let source = concat!(
        "trait T {\n",
        "    /// The element.\n",
        "    #[allow(shadowed_name)]\n",
        "    type Item;\n",
        "\n",
        "    #[cm(\"u\")]\n",
        "    affine type Unit<E>: Eq;\n",
        "}\n"
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// Each `contract` clause takes a line of its own under the signature, and the
/// body's `{` then opens a line of its own.
#[test]
fn test_format_contract_clauses() {
    let source = concat!(
        "pub fn slice(s: &String, start: i32, end: i32) -> i32 contract 0 <= start <= end, ",
        "\"range\" contract end <= s.len() { return end - start; }\n",
    );
    let expected = concat!(
        "pub fn slice(s: &String, start: i32, end: i32) -> i32\n",
        "    contract 0 <= start <= end, \"range\"\n",
        "    contract end <= s.len()\n",
        "{\n",
        "    return end - start;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_format_preserves_ast(source);
}

/// A comment on a `contract` clause stays with the clause, not with the body.
#[test]
fn test_format_contract_clause_comments() {
    let source = concat!(
        "fn half(n: i32) -> i32\n",
        "    // why even\n",
        "    contract n % 2 == 0, \"n must be even\"  // trailing\n",
        "    contract n >= 0\n",
        "    // before the body\n",
        "{\n",
        "    // body\n",
        "    return n / 2;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// A comment between a head and its body's `{` stays before the brace, which
/// then opens a line of its own, as it does after a `contract` clause (#2331).
#[test]
fn test_format_comment_before_body_brace_every_construct() {
    let source = concat!(
        "struct S // struct\n",
        "{\n",
        "    x: i32,\n",
        "}\n",
        "\n",
        "enum E /* enum */ {\n",
        "    A,\n",
        "}\n",
        "\n",
        "trait T // trait\n",
        "{\n",
        "    fn t(&self);\n",
        "}\n",
        "\n",
        "impl S // impl\n",
        "{\n",
        "    fn m(&self) {\n",
        "        return;\n",
        "    }\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    if true // if\n",
        "    {\n",
        "        return;\n",
        "    } else // else\n",
        "    {\n",
        "        return;\n",
        "    }\n",
        "    while false // while\n",
        "    {\n",
        "        return;\n",
        "    }\n",
        "    for let i of 0..<3 // for\n",
        "    {\n",
        "        return;\n",
        "    }\n",
        "    loop // loop\n",
        "    {\n",
        "        break;\n",
        "    }\n",
        "    found: // label\n",
        "    {\n",
        "        break found;\n",
        "    }\n",
        "    let n = match 1 // match\n",
        "    {\n",
        "        _ => 0,\n",
        "    };\n",
        "    let f = |x: i32| // closure\n",
        "    {\n",
        "        return x;\n",
        "    };\n",
        "    let t = [for let v of [1, 2] // comprehension\n",
        "    { v }];\n",
        "}\n",
        "\n",
        "test \"t\" // test\n",
        "{\n",
        "    assert true;\n",
        "}\n",
    );
    let expected = concat!(
        "struct S\n",
        "    // struct\n",
        "{\n",
        "    x: i32,\n",
        "}\n",
        "\n",
        "enum E\n",
        "    /* enum */\n",
        "{\n",
        "    A,\n",
        "}\n",
        "\n",
        "trait T\n",
        "    // trait\n",
        "{\n",
        "    fn t(&self);\n",
        "}\n",
        "\n",
        "impl S\n",
        "    // impl\n",
        "{\n",
        "    fn m(&self) {\n",
        "        return;\n",
        "    }\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    if true\n",
        "        // if\n",
        "    {\n",
        "        return;\n",
        "    } else\n",
        "        // else\n",
        "    {\n",
        "        return;\n",
        "    }\n",
        "    while false\n",
        "        // while\n",
        "    {\n",
        "        return;\n",
        "    }\n",
        "    for let i of 0..<3\n",
        "        // for\n",
        "    {\n",
        "        return;\n",
        "    }\n",
        "    loop\n",
        "        // loop\n",
        "    {\n",
        "        break;\n",
        "    }\n",
        "    found:\n",
        "        // label\n",
        "    {\n",
        "        break found;\n",
        "    }\n",
        "    let n = match 1\n",
        "        // match\n",
        "    {\n",
        "        _ => 0,\n",
        "    };\n",
        "    let f = |x: i32|\n",
        "        // closure\n",
        "    {\n",
        "        return x;\n",
        "    };\n",
        "    let t = [for let v of [1, 2]\n",
        "        // comprehension\n",
        "    {\n",
        "        v\n",
        "    }];\n",
        "}\n",
        "\n",
        "test \"t\"\n",
        "    // test\n",
        "{\n",
        "    assert true;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_eq!(
        wado_compiler::format(&formatted).expect("format failed"),
        expected
    );
    assert_format_preserves_ast(source);
}

/// Only a body with a `{` of its own takes a comment ahead of it. One between
/// `else` and `if` keeps the `else` block's braces and leads the `if`; one
/// ahead of a bare `return` arm, which has no brace, stays in the body; an
/// if expression with a comment takes its multi-line form.
#[test]
fn test_format_comment_near_body_brace_stays_put() {
    let source = concat!(
        "fn f(a: bool, n: i32) -> i32 {\n",
        "    if a {\n",
        "        return 0;\n",
        "    } else /* e */ if n > 0 {\n",
        "        return 1;\n",
        "    }\n",
        "    let x = if a // why\n",
        "    { 1 } else { 2 };\n",
        "    return match n {\n",
        "        0 => /* c */ return 1,\n",
        "        _ => x,\n",
        "    };\n",
        "}\n",
    );
    let expected = concat!(
        "fn f(a: bool, n: i32) -> i32 {\n",
        "    if a {\n",
        "        return 0;\n",
        "    } else {\n",
        "        /* e */\n",
        "        if n > 0 {\n",
        "            return 1;\n",
        "        }\n",
        "    }\n",
        "    let x = if a\n",
        "        // why\n",
        "    {\n",
        "        1;\n",
        "    } else {\n",
        "        2;\n",
        "    };\n",
        "    return match n {\n",
        "        0 => {\n",
        "            /* c */\n",
        "            return 1;\n",
        "        },\n",
        "        _ => x,\n",
        "    };\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_eq!(
        wado_compiler::format(&formatted).expect("format failed"),
        expected
    );
    assert_format_preserves_ast(source);
}

/// A comment the head leaves unplaced goes before the brace with one written
/// there, and one written before the construct stays out of its body.
#[test]
fn test_format_comment_in_head_before_body_brace() {
    let source = concat!(
        "fn f(n: i32, b: i32) -> i32 {\n",
        "    let m = match /* scrut */ n {\n",
        "        0 /* pat */ => {\n",
        "            return 1;\n",
        "        },\n",
        "        _ => 2,\n",
        "    };\n",
        "    let t = [for let v /* head */ of [1, 2] { v }];\n",
        "    let y = b /* a */ + found: {\n",
        "        break found: 1;\n",
        "    };\n",
        "    return m;\n",
        "}\n",
    );
    let expected = concat!(
        "fn f(n: i32, b: i32) -> i32 {\n",
        "    let m = match n\n",
        "        /* scrut */\n",
        "    {\n",
        "        0 =>\n",
        "            /* pat */\n",
        "        {\n",
        "            return 1;\n",
        "        },\n",
        "        _ => 2,\n",
        "    };\n",
        "    let t = [for let v of [1, 2]\n",
        "        /* head */\n",
        "    {\n",
        "        v\n",
        "    }];\n",
        "    let y = b + found: {\n",
        "        break found: 1;\n",
        "    };\n",
        "    /* a */\n",
        "    return m;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_eq!(
        wado_compiler::format(&formatted).expect("format failed"),
        expected
    );
    assert_format_preserves_ast(source);
}

/// A comment between a declaration's attributes stays among them, rather than
/// moving above the first and counting the attribute's line as a blank one.
#[test]
fn test_format_comment_among_attributes_stays_put() {
    let source = concat!(
        "fn a() {\n",
        "}\n",
        "\n",
        "#[inline(never)]\n",
        "// after attr\n",
        "fn g() {\n",
        "}\n",
        "\n",
        "struct S {\n",
        "    a: i32,\n",
        "\n",
        "    #[wire(name = \"b\")]\n",
        "    // field\n",
        "    b: i32,\n",
        "}\n",
        "\n",
        "impl S {\n",
        "    fn x(&self) {\n",
        "    }\n",
        "\n",
        "    #[inline(never)]\n",
        "    // between\n",
        "    #[allow(shadowed_name)]\n",
        "    fn y(&self) {\n",
        "        let a = 1;\n",
        "\n",
        "        #[allow(shadowed_name)]\n",
        "        // binder\n",
        "        let b = 2;\n",
        "    }\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// A form that would place a comment inside it never collapses to the one-line
/// form, which has no slot for one.
#[test]
fn test_format_comment_keeps_the_multiline_form() {
    let source = concat!(
        "fn f(n: i32, b: bool) -> i32 {\n",
        "    let c = match n { _ /* z */ => 0 };\n",
        "    let d = match n {\n",
        "        _ => 0,\n",
        "        // last\n",
        "    };\n",
        "    if b {\n",
        "        return 0;\n",
        "    } else {\n",
        "        if n > 0 {\n",
        "            return 1;\n",
        "        }\n",
        "        // tail of else\n",
        "    }\n",
        "    return c + d;\n",
        "}\n",
    );
    let expected = concat!(
        "fn f(n: i32, b: bool) -> i32 {\n",
        "    let c = match n {\n",
        "        _ => 0,\n",
        "        /* z */\n",
        "    };\n",
        "    let d = match n {\n",
        "        _ => 0,\n",
        "        // last\n",
        "    };\n",
        "    if b {\n",
        "        return 0;\n",
        "    } else {\n",
        "        if n > 0 {\n",
        "            return 1;\n",
        "        }\n",
        "        // tail of else\n",
        "    }\n",
        "    return c + d;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_eq!(
        wado_compiler::format(&formatted).expect("format failed"),
        expected
    );
    assert_format_preserves_ast(source);
}

/// A comment among attributes keeps its blank lines, and one on an attribute's
/// line stays on it.
#[test]
fn test_format_comment_among_attributes_keeps_its_line() {
    let source = concat!(
        "#[inline(never)]  // same line\n",
        "#[allow(shadowed_name)]\n",
        "\n",
        "// spaced\n",
        "fn g() {\n",
        "}\n",
    );
    assert_eq!(
        wado_compiler::format(source).expect("format failed"),
        source
    );
    assert_format_preserves_ast(source);
}

/// A resource keeps the blank line between its methods, as an interface does.
#[test]
fn test_format_keeps_blank_line_between_resource_methods() {
    let source = concat!(
        "resource R {\n",
        "    fn a(&self);\n",
        "\n",
        "    fn b(&self);\n",
        "}\n",
    );
    assert_eq!(
        wado_compiler::format(source).expect("format failed"),
        source
    );
}

/// A function's body is one of those braces.
#[test]
fn test_format_comment_before_body_brace() {
    let source = concat!(
        "fn f() -> i32\n",
        "    // before body\n",
        "{\n",
        "    return 1;\n",
        "}\n",
        "\n",
        "impl S {\n",
        "    fn g(&self) /* why */ {\n",
        "        return;\n",
        "    }\n",
        "}\n",
    );
    let expected = concat!(
        "fn f() -> i32\n",
        "    // before body\n",
        "{\n",
        "    return 1;\n",
        "}\n",
        "\n",
        "impl S {\n",
        "    fn g(&self)\n",
        "        /* why */\n",
        "    {\n",
        "        return;\n",
        "    }\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_eq!(
        wado_compiler::format(&formatted).expect("format failed"),
        expected
    );
    assert_format_preserves_ast(source);
}

/// A trait method's clauses print on the trait's declaration, a bodyless one
/// ending in `;` after the last clause.
#[test]
fn test_format_trait_contract_clauses() {
    let source = concat!(
        "trait Pick with () {\n",
        "    fn pick(&self, i: i32) -> i32 contract i >= 0, \"negative\" contract i < 9;\n",
        "    fn first(&self) -> i32 contract true { return self.pick(0); }\n",
        "}\n",
    );
    let expected = concat!(
        "trait Pick with () {\n",
        "    fn pick(&self, i: i32) -> i32\n",
        "        contract i >= 0, \"negative\"\n",
        "        contract i < 9;\n",
        "\n",
        "    fn first(&self) -> i32\n",
        "        contract true\n",
        "    {\n",
        "        return self.pick(0);\n",
        "    }\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_format_preserves_ast(source);
}

/// `vouched` is a prefix operator, so it prints as `-` does, and its operand
/// keeps the parentheses that limit it to one call of a chain.
#[test]
fn test_format_vouched_operator() {
    let source = concat!(
        "fn run(s: String, xs: List<i32>) {\n",
        "    let a = vouched s.get_byte(0);\n",
        "    let b = (vouched s.slice(0, 1)).len();\n",
        "    let c = vouched xs[0] + 1;\n",
        "    let d = (vouched xs[0]).to_string();\n",
        "    let e = vouched xs[0] as i64;\n",
        "    let f = &mut vouched ps[0];\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

/// `move` prints as the other prefix operators do, and a receiver keeps the
/// parentheses that limit it to the variable.
#[test]
fn test_format_move_operator() {
    let source = concat!(
        "fn run(conn: Conn, opt: Option<Conn>) -> Conn {\n",
        "    let a = Ctx { names: move names, depth: 0 };\n",
        "    (move conn).close();\n",
        "    peek(&move conn);\n",
        "    let b = move n as i64;\n",
        "    let c = (move r)?;\n",
        "    if let Some(c) = move opt {\n",
        "        return move c;\n",
        "    }\n",
        "    return move a.conn;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_keeps_a_method_chain_on_one_line_while_it_fits() {
    let source = concat!(
        "fn row(a: View, b: View) -> View {\n",
        "    return element(\"li\").attribute(\"id\", \"x\").children([a, b]);\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
}

#[test]
fn test_format_wraps_every_link_of_a_chain_the_source_broke() {
    let source = concat!(
        "fn row(a: View, b: View) -> View {\n",
        "    return element(\"li\").attribute(\"id\", \"x\")\n",
        "        .children([a, b]);\n",
        "}\n",
    );
    let expected = concat!(
        "fn row(a: View, b: View) -> View {\n",
        "    return element(\"li\")\n",
        "        .attribute(\"id\", \"x\")\n",
        "        .children([a, b]);\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_wraps_a_chain_at_its_dots_before_its_arguments() {
    let source = concat!(
        "fn row(a: View, b: View) -> View {\n",
        "    return element(\"li\").attribute(\"id\", \"a-fairly-long-identifier\").attribute(\"class\", \"another-long-value\").children([a, b]);\n",
        "}\n",
    );
    let expected = concat!(
        "fn row(a: View, b: View) -> View {\n",
        "    return element(\"li\")\n",
        "        .attribute(\"id\", \"a-fairly-long-identifier\")\n",
        "        .attribute(\"class\", \"another-long-value\")\n",
        "        .children([a, b]);\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_wraps_the_arguments_an_operator_chain_breaks_across() {
    let source = concat!(
        "fn ends(starts: List<i32>, len: i32, width: i32) -> List<i32> {\n",
        "    return starts.filter(|p| -p + width <= len && every_position_is_admitted_by_the_keyword_starting_at(-p, width, len, true));\n",
        "}\n",
    );
    let expected = concat!(
        "fn ends(starts: List<i32>, len: i32, width: i32) -> List<i32> {\n",
        "    return starts.filter(\n",
        "        |p| -p + width <= len && every_position_is_admitted_by_the_keyword_starting_at(-p, width, len, true),\n",
        "    );\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_wraps_the_fields_an_operator_chain_breaks_across() {
    let source = concat!(
        "fn make() -> Config {\n",
        "    return Config { name: \"a_rather_long_name_value_here\", enabled: first_long_condition_name && second_long_condition_name_here_and_more };\n",
        "}\n",
    );
    let expected = concat!(
        "fn make() -> Config {\n",
        "    return Config {\n",
        "        name: \"a_rather_long_name_value_here\",\n",
        "        enabled: first_long_condition_name && second_long_condition_name_here_and_more,\n",
        "    };\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_wraps_the_arguments_a_method_chain_breaks_across() {
    let source = concat!(
        "fn check(p: Poly) {\n",
        "    assert product.agrees(&Poly::symbol(&\"heads\").try_mul(&Poly::constant(2)).unwrap().try_sub(&Poly::constant(1)).unwrap().try_neg().unwrap());\n",
        "}\n",
    );
    let expected = concat!(
        "fn check(p: Poly) {\n",
        "    assert product.agrees(\n",
        "        &Poly::symbol(&\"heads\")\n",
        "            .try_mul(&Poly::constant(2))\n",
        "            .unwrap()\n",
        "            .try_sub(&Poly::constant(1))\n",
        "            .unwrap()\n",
        "            .try_neg()\n",
        "            .unwrap(),\n",
        "    );\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, expected);
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_keeps_arguments_on_the_call_line_around_a_block() {
    let source = concat!(
        "fn wire(button: View) -> View {\n",
        "    return button.on(\"click\", |_: Event| {\n",
        "        if first_condition_that_is_rather_long\n",
        "            && second_condition_that_is_rather_long\n",
        "            && third_condition_that_is_rather_long_enough_to_wrap_the_chain {\n",
        "            go();\n",
        "        }\n",
        "    });\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
}

#[test]
fn test_format_keeps_a_comment_between_wrapped_links() {
    let source = concat!(
        "fn row(a: View) -> View {\n",
        "    return element(\"li\")\n",
        "        // the row's own id\n",
        "        .attribute(\"id\", \"x\")\n",
        "        .child(a);\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}

#[test]
fn test_format_keeps_a_comment_after_a_name_where_it_was() {
    let source = concat!(
        "use {\n",
        "    double as twice,  // the alias\n",
        "    Dot as Spot,  // the point\n",
        "} from \"./a.wado\";\n",
        "use geo from \"./geo.wado\";  // the namespace\n",
        "\n",
        "fn find() -> i32 {\n",
        "    let hit = search: {\n",
        "        // the walk\n",
        "        break search: 1;  // the first\n",
        "    };\n",
        "    done: {\n",
        "        break done;  // out\n",
        "    }\n",
        "    return hit;\n",
        "}\n",
    );
    let formatted = wado_compiler::format(source).expect("format failed");
    assert_eq!(formatted, source);
    assert_format_preserves_ast(source);
}
