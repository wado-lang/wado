//! `Engine::open_document_with_invocations`: a precomputed redirect index
//! (built by a runtime-backed host that ran the generators) drives the
//! redirect of a `use { ... } from "<schema>" with { generator }` directly,
//! bypassing consume-only on-disk discovery.
//!
//! This pins the Engine contract that the native `wado query` path relies
//! on, independent of the CLI's wasmtime pipeline: the loader resolves a
//! `kiln:` redirect URI by stripping the scheme and calling
//! `CompilerHost::load_source`, so an in-memory host serving the
//! generated module at that path is enough to exercise it.

use wado_compiler::kiln::InvocationIndex;
use wado_lsp::test_support::in_memory_host;
use wado_lsp::{Engine, Severity};

const ENTRY_URI: &str = "file:///entry.wado";
const ENTRY_SRC: &str = "use { parse } from \"./schema.g4\" with { generator: { module: \"./gen.wado\" } };\n\
                         fn run() { let _ = parse(); }\n";
const GENERATED: &str = "pub fn parse() -> i32 { return 1; }\n";

fn errors(diags: &[wado_lsp::Diagnostic]) -> Vec<&wado_lsp::Diagnostic> {
    diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect()
}

#[test]
fn an_injected_index_resolves_the_clause_and_leaves_none_stale() {
    futures::executor::block_on(async {
        // A clause the injected index answers, in a package with no
        // generator metadata on disk. The generated module is served at the
        // kiln URI's stripped path.
        let host = in_memory_host(&[
            ("/gen/out.wado", GENERATED),
            (
                "/wado.toml",
                "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n",
            ),
        ]);
        let mut index = InvocationIndex::new();
        // `decl_file` is the entry filename the loader sees, i.e.
        // `Uri::to_filename(ENTRY_URI)`.
        index.insert("/entry.wado", "./schema.g4", "kiln:/gen/out.wado");

        let mut engine = Engine::new();
        engine.open_document_with_invocations(ENTRY_URI, ENTRY_SRC.to_string(), index);

        let diags = engine.diagnostics(ENTRY_URI, &host).await;
        assert!(
            errors(&diags).is_empty(),
            "the injected redirect should resolve `parse`, got {:#?}",
            errors(&diags),
        );
        assert!(
            !diags.iter().any(|d| d.code == "KILN_STALE_CACHE"),
            "an injected index must bypass consume-only discovery, got {diags:#?}",
        );
    });
}

#[test]
fn without_injection_the_clause_resolves_nothing() {
    futures::executor::block_on(async {
        // Same entry, no injected index and no generated module on disk → no
        // redirect. Proves the injection above is what made the query
        // resolve.
        let host = in_memory_host(&[]);
        let mut engine = Engine::new();
        engine.open_document(ENTRY_URI, ENTRY_SRC.to_string());

        let diags = engine.diagnostics(ENTRY_URI, &host).await;
        assert!(
            !errors(&diags).is_empty(),
            "without the redirect, the clause must resolve no module",
        );
    });
}
