# gale-rust

A Rust parser for Wado programs: the
[grammars-v4](https://github.com/antlr/grammars-v4/tree/master/rust) Rust
grammar, built by [Gale](../package-gale/README.md), with the base classes its
predicates call ported to Wado. Every `.rs` file in this repository parses
clean with it.

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { parse_rust } from "wado-lang:gale-rust";

test {
    let result = parse_rust("fn main() {}");
    assert result.diagnostics.is_empty();
}
```

`parse_rust` returns the generated parser's result: a flat concrete syntax
tree (`result.cst`), the tokens (`result.tokens`), and the diagnostics.
`tree_hash` folds a tree into one number, so two parses can be compared.
`diagnose` renders the syntax errors, the one function the component exports.
`token_kind_name` and the constants of the `NodeKind` and `TokenKind` types the
package re-exports name the node and token kinds.

## Tools

- `tools/corpus_check.wado` parses a list of Rust files and reports the ones
  that fail.
- `tools/rust_rules.wado` lists where a file breaks the repository's own rules
  for Rust, or holds the counts to a baseline per rule; `mise run check-rust-rules`
  runs it. `src/rules.wado` holds the rules.
- `benchmark/parse.wado` times the parser on `benchmark/input.rs`.
- `benchmark/nesting.wado` times the same statements nested in blocks to each
  depth, per kilobyte.
