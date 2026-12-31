//! Integration tests for `Engine::definition_by_symbol` — resolving a
//! Wado symbol notation (`MODULE#SYMBOL`) to a definition location.

use std::assert_matches;
use wado_compiler::{InMemoryCompilerHost, symbol_notation};
use wado_lsp::test_support::in_memory_host;
use wado_lsp::{DefinitionResult, DocumentHighlight, Engine, ReferenceLocation, SymbolQueryError};

const ENTRY_URI: &str = "file:///__wado_query__.wado";

/// Build an engine over a synthetic entry that imports `module_spec`, serving
/// `files` (plus the entry) through the host.
fn engine_for(files: &[(&str, &str)], module_spec: &str) -> (Engine, InMemoryCompilerHost) {
    let entry_src = format!("use __q from \"{module_spec}\";\n");
    let mut all: Vec<(&str, &str)> = files.to_vec();
    let leaked: &'static str = Box::leak(entry_src.into_boxed_str());
    all.push(("/__wado_query__.wado", leaked));
    let host = in_memory_host(&all);
    let mut engine = Engine::new();
    engine.open_document(ENTRY_URI, leaked.to_string());
    (engine, host)
}

/// Resolve `notation` against a synthetic entry that imports `module_spec`,
/// with `lib_path`/`lib_src` served as the target module.
async fn resolve(
    lib_path: &str,
    lib_src: &str,
    module_spec: &str,
    notation: &str,
) -> Result<DefinitionResult, SymbolQueryError> {
    let (engine, host) = engine_for(&[(lib_path, lib_src)], module_spec);
    let parsed = symbol_notation::parse(notation).expect("notation parses");
    engine
        .definition_by_symbol(ENTRY_URI, &parsed, true, &host)
        .await
}

async fn references(
    files: &[(&str, &str)],
    module_spec: &str,
    notation: &str,
    include_declaration: bool,
) -> Result<Vec<ReferenceLocation>, SymbolQueryError> {
    let (engine, host) = engine_for(files, module_spec);
    let parsed = symbol_notation::parse(notation).expect("notation parses");
    engine
        .references_by_symbol(ENTRY_URI, &parsed, include_declaration, true, &host)
        .await
}

async fn highlights(
    lib_path: &str,
    lib_src: &str,
    module_spec: &str,
    notation: &str,
) -> Result<(String, Vec<DocumentHighlight>), SymbolQueryError> {
    let (engine, host) = engine_for(&[(lib_path, lib_src)], module_spec);
    let parsed = symbol_notation::parse(notation).expect("notation parses");
    engine
        .document_highlight_by_symbol(ENTRY_URI, &parsed, true, &host)
        .await
}

async fn hover(
    lib_path: &str,
    lib_src: &str,
    module_spec: &str,
    notation: &str,
) -> Result<wado_lsp::HoverResult, SymbolQueryError> {
    hover_view(lib_path, lib_src, module_spec, notation, true).await
}

async fn hover_view(
    lib_path: &str,
    lib_src: &str,
    module_spec: &str,
    notation: &str,
    public_only: bool,
) -> Result<wado_lsp::HoverResult, SymbolQueryError> {
    let (engine, host) = engine_for(&[(lib_path, lib_src)], module_spec);
    let parsed = symbol_notation::parse(notation).expect("notation parses");
    engine
        .hover_by_symbol(ENTRY_URI, &parsed, public_only, &host)
        .await
}

#[test]
fn free_function_in_local_module() {
    futures::executor::block_on(async {
        let lib = "pub fn helper() -> i32 { return 1; }\n";
        let result = resolve("./lib.wado", lib, "./lib.wado", "./lib.wado#helper")
            .await
            .expect("resolves free function");
        assert_eq!(result.uri, "file:///lib.wado");
        // `helper` name span: codepoints 7..13 on line 0.
        assert_eq!(result.range.start.line, 0);
        assert_eq!(result.range.start.character, 7);
        assert_eq!(result.range.end.character, 13);
    });
}

#[test]
fn type_in_local_module() {
    futures::executor::block_on(async {
        let lib = "pub struct Point { x: i32, y: i32 }\n";
        let result = resolve("./geo.wado", lib, "./geo.wado", "./geo.wado#Point")
            .await
            .expect("resolves struct type");
        assert_eq!(result.uri, "file:///geo.wado");
        assert_eq!(result.range.start.line, 0);
        assert_eq!(result.range.start.character, 11);
        assert_eq!(result.range.end.character, 16);
    });
}

#[test]
fn unknown_symbol_lists_public_symbols() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub fn helper() -> i32 { return 1; }\n",
            "pub struct Widget { x: i32 }\n",
            "fn private_helper() -> i32 { return 2; }\n",
        );
        let err = resolve("./lib.wado", lib, "./lib.wado", "./lib.wado#missing")
            .await
            .expect_err("missing symbol is an error");
        match err {
            SymbolQueryError::NotFound { available } => {
                // Public items are suggested; private ones are not.
                assert_eq!(available, vec!["Widget".to_string(), "helper".to_string()]);
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
    });
}

#[test]
fn references_finds_use_sites() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub fn helper() -> i32 { return 1; }\n",
            "pub fn use_it() -> i32 { return helper(); }\n",
        );
        let refs = references(
            &[("./lib.wado", lib)],
            "./lib.wado",
            "./lib.wado#helper",
            false,
        )
        .await
        .expect("resolves references");
        // The call site inside `use_it` on line 1, codepoints 32..38.
        assert_eq!(refs.len(), 1, "got: {refs:?}");
        assert_eq!(refs[0].uri, "file:///lib.wado");
        assert_eq!(refs[0].range.start.line, 1);
        assert_eq!(refs[0].range.start.character, 32);
        assert_eq!(refs[0].range.end.character, 38);
    });
}

#[test]
fn references_include_declaration() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub fn helper() -> i32 { return 1; }\n",
            "pub fn use_it() -> i32 { return helper(); }\n",
        );
        let refs = references(
            &[("./lib.wado", lib)],
            "./lib.wado",
            "./lib.wado#helper",
            true,
        )
        .await
        .expect("resolves references");
        // Declaration (0, 7..13) then the call (1, 32..38).
        let ranges: Vec<(u32, u32)> = refs
            .iter()
            .map(|r| (r.range.start.line, r.range.start.character))
            .collect();
        assert_eq!(ranges, vec![(0, 7), (1, 32)]);
    });
}

#[test]
fn document_highlight_classifies_occurrences() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub fn helper() -> i32 { return 1; }\n",
            "pub fn use_it() -> i32 { return helper(); }\n",
        );
        let (def_uri, hl) = highlights("./lib.wado", lib, "./lib.wado", "./lib.wado#helper")
            .await
            .expect("resolves highlights");
        assert_eq!(def_uri, "file:///lib.wado");
        use wado_lsp::HighlightKind;
        let summary: Vec<(u32, u32, HighlightKind)> = hl
            .iter()
            .map(|h| (h.range.start.line, h.range.start.character, h.kind))
            .collect();
        assert_eq!(
            summary,
            vec![(0, 7, HighlightKind::Write), (1, 32, HighlightKind::Read),]
        );
    });
}

#[test]
fn hover_renders_function_signature() {
    futures::executor::block_on(async {
        let lib = "pub fn add(a: i32, b: i32) -> i32 { return a + b; }\n";
        let result = hover("./lib.wado", lib, "./lib.wado", "./lib.wado#add")
            .await
            .expect("resolves hover");
        assert!(
            result
                .contents
                .value
                .contains("fn add(a: i32, b: i32) -> i32"),
            "got: {}",
            result.contents.value
        );
    });
}

/// A trait method's clauses live in a hidden holder, not on the method.
#[test]
fn hover_shows_a_trait_methods_contract() {
    futures::executor::block_on(async {
        let lib = "pub trait Pick with () {\n    fn size(&self) -> i32;\n\n    fn pick(&self, i: i32) -> i32\n        contract 0 <= i < self.size();\n}\n";
        let result = hover("./lib.wado", lib, "./lib.wado", "./lib.wado#Pick::pick")
            .await
            .expect("resolves hover");
        assert_eq!(
            result.contents.value,
            "```wado\nfn pick(&self, i: i32) -> i32\n    contract 0 <= i < self.size()\n```"
        );
    });
}

#[test]
fn hover_struct_default_view_elides_private_fields() {
    futures::executor::block_on(async {
        // Default (public) view matches `wado doc`: non-`pub` fields collapse to `..`.
        let lib = "pub struct Point { pub x: i32, secret: i32 }\n";
        let result = hover("./geo.wado", lib, "./geo.wado", "./geo.wado#Point")
            .await
            .expect("resolves hover");
        assert!(
            result
                .contents
                .value
                .contains("struct Point { x: i32, .. }"),
            "got: {}",
            result.contents.value
        );
    });
}

#[test]
fn hover_struct_all_view_shows_private_fields() {
    futures::executor::block_on(async {
        let lib = "pub struct Point { pub x: i32, secret: i32 }\n";
        let result = hover_view("./geo.wado", lib, "./geo.wado", "./geo.wado#Point", false)
            .await
            .expect("resolves hover");
        assert!(
            result
                .contents
                .value
                .contains("struct Point { x: i32, secret: i32 }"),
            "got: {}",
            result.contents.value
        );
    });
}

#[test]
fn hover_type_lists_impl_methods() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub struct Counter { n: i32 }\n",
            "impl Counter { pub fn get(&self) -> i32 { return self.n; } fn helper(&self) -> i32 { return 0; } }\n",
        );
        // Default view: the struct decl plus the public method, as Wado syntax.
        let result = hover("./c.wado", lib, "./c.wado", "./c.wado#Counter")
            .await
            .expect("resolves hover");
        let v = &result.contents.value;
        assert!(v.contains("impl Counter {"), "got: {v}");
        assert!(v.contains("pub fn get(&self) -> i32"), "got: {v}");
        // Private inherent method hidden in the public view.
        assert!(!v.contains("helper"), "private method leaked: {v}");

        // `--all` shows the private inherent method too.
        let all = hover_view("./c.wado", lib, "./c.wado", "./c.wado#Counter", false)
            .await
            .expect("resolves hover --all");
        assert!(
            all.contents.value.contains("fn helper(&self)"),
            "got: {}",
            all.contents.value
        );
    });
}

/// A type's hover lists its impls as `wado doc` does: with the clauses that
/// bind each method, and without an impl of a trait below `pub`.
#[test]
fn hover_type_lists_impls_as_the_page_does() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub trait Pick with () {\n    fn pick(&self, i: i32) -> i32\n        contract i >= 0;\n}\n",
            "trait Hid {\n    fn hid(&self) -> i32;\n}\n",
            "pub struct Deck {}\n",
            "impl Pick for Deck {\n    fn pick(&self, i: i32) -> i32 { return i; }\n}\n",
            "impl Hid for Deck {\n    fn hid(&self) -> i32 { return 0; }\n}\n",
        );
        let result = hover("./d.wado", lib, "./d.wado", "./d.wado#Deck")
            .await
            .expect("resolves hover");
        let v = &result.contents.value;
        assert!(
            v.contains("impl Pick for Deck {\n    fn pick(&self, i: i32) -> i32\n        contract i >= 0\n}"),
            "got: {v}"
        );
        assert!(!v.contains("Hid"), "an impl of a private trait leaked: {v}");
    });
}

/// A marker's written-out method names each type as its declaration does.
#[test]
fn hover_type_spells_a_written_out_impl_as_source() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub affine variant Timer { Pending(AsyncCall<()>), Done }\n",
            "impl Waitable for Timer;\n",
        );
        let result = hover("./t.wado", lib, "./t.wado", "./t.wado#Timer")
            .await
            .expect("resolves hover");
        let v = &result.contents.value;
        assert!(v.contains("fn wait_on(&self) -> WaitOn\n"), "got: {v}");
    });
}

/// A default argument keeps the parens its parse needs.
#[test]
fn hover_keeps_parens_in_a_default_argument() {
    futures::executor::block_on(async {
        let lib = "pub fn scaled(n: i32 = (1 + 2) * 3) -> i32 { return n; }\n";
        let result = hover("./s.wado", lib, "./s.wado", "./s.wado#scaled")
            .await
            .expect("resolves hover");
        let v = &result.contents.value;
        assert!(v.contains("n: i32 = (1 + 2) * 3"), "got: {v}");
    });
}

#[test]
fn hover_renders_enum_definition_with_cases() {
    futures::executor::block_on(async {
        let lib = "pub enum Color { Red, Green, Blue }\n";
        let result = hover("./c.wado", lib, "./c.wado", "./c.wado#Color")
            .await
            .expect("resolves hover");
        assert!(
            result
                .contents
                .value
                .contains("enum Color { Red, Green, Blue }"),
            "got: {}",
            result.contents.value
        );
    });
}

#[test]
fn resolves_associated_function() {
    futures::executor::block_on(async {
        let lib =
            "pub struct Point { x: i32 }\nimpl Point { pub fn zero() -> i32 { return 0; } }\n";
        let result = resolve("./geo.wado", lib, "./geo.wado", "./geo.wado#Point::zero")
            .await
            .expect("resolves associated function");
        assert_eq!(result.uri, "file:///geo.wado");
        // `zero` name span is on line 1 (the impl line).
        assert_eq!(result.range.start.line, 1);
    });
}

#[test]
fn resolves_instance_method_with_dot() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub struct Counter { n: i32 }\n",
            "impl Counter { pub fn incr(&mut self) { self.n = self.n + 1; } }\n",
        );
        let result = resolve("./c.wado", lib, "./c.wado", "./c.wado#Counter.incr")
            .await
            .expect("resolves instance method via `.`");
        assert_eq!(result.uri, "file:///c.wado");
        assert_eq!(result.range.start.line, 1);
    });
}

#[test]
fn resolves_trait_impl_method() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub struct P { x: i32 }\n",
            "pub trait Show { fn show(&self) -> i32; }\n",
            "impl Show for P { fn show(&self) -> i32 { return self.x; } }\n",
        );
        let result = resolve("./p.wado", lib, "./p.wado", "./p.wado#P^Show::show")
            .await
            .expect("resolves trait-impl method");
        assert_eq!(result.uri, "file:///p.wado");
        // The `impl Show for P` is on line 2.
        assert_eq!(result.range.start.line, 2);
    });
}

#[test]
fn resolves_method_on_generic_type() {
    futures::executor::block_on(async {
        let lib = concat!(
            "pub struct Wrapper<T> { value: T }\n",
            "impl<T> Wrapper<T> { pub fn len(&self) -> i32 { return 0; } }\n",
        );
        let result = resolve("./b.wado", lib, "./b.wado", "./b.wado#Wrapper<i32>::len")
            .await
            .expect("resolves method on generic type by base name");
        assert_eq!(result.uri, "file:///b.wado");
        assert_eq!(result.range.start.line, 1);
    });
}

#[test]
fn hover_renders_method_signature() {
    futures::executor::block_on(async {
        let lib =
            "pub struct Point { x: i32 }\nimpl Point { pub fn zero() -> i32 { return 0; } }\n";
        let result = hover("./geo.wado", lib, "./geo.wado", "./geo.wado#Point::zero")
            .await
            .expect("resolves method hover");
        assert!(
            result.contents.value.contains("fn zero() -> i32"),
            "got: {}",
            result.contents.value
        );
    });
}

#[test]
fn unknown_method_errors() {
    futures::executor::block_on(async {
        let lib =
            "pub struct Point { x: i32 }\nimpl Point { pub fn zero() -> i32 { return 0; } }\n";
        let err = resolve("./geo.wado", lib, "./geo.wado", "./geo.wado#Point::nope")
            .await
            .expect_err("missing method is an error");
        assert_matches!(err, SymbolQueryError::NotFound { .. });
    });
}
