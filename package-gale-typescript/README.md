# gale-typescript

A TypeScript parser for Wado programs: the
[grammars-v4](https://github.com/antlr/grammars-v4/tree/master/javascript/typescript)
TypeScript grammar, built by [Gale](../package-gale/README.md), with the base
classes its predicates and actions call ported to Wado.

```wado
use { parse_typescript } from "wado-lang:gale-typescript";

let result = parse_typescript("const x: number = 1;");
assert result.diagnostics.is_empty();
```

`parse_typescript` returns the generated parser's result: a flat concrete
syntax tree (`result.cst`), the tokens (`result.tokens`), and the diagnostics.
`tokenize_typescript` returns the tokens alone. `tree_hash` folds a tree into
one number, so two parses can be compared, and `to_string_tree` prints it in
the form ANTLR4 prints. `diagnose` renders the syntax errors, the one function
the component exports. `token_kind_name` and the constants of the `NodeKind`
and `TokenKind` types the package re-exports name the node and token kinds.

## Tools

- `tools/corpus_check.wado` parses a list of TypeScript files and reports the
  ones that fail.
- `tools/tree.wado` prints the tree of each file it is given.
- `benchmark/parse.wado` times the parser on `benchmark/input.ts`.
