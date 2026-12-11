//! What the test targets share.

/// A generated name that Wado cannot spell shows as a parse error.
pub fn assert_parses(source: &str) {
    let parsed = wado_compiler::parse(source);
    assert!(
        parsed.lex_errors.is_empty() && parsed.errors.is_empty(),
        "{:?}\n{source}",
        parsed.errors
    );
}
