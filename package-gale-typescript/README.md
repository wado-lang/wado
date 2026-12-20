# gale-typescript

A TypeScript parser for Wado programs: the
[grammars-v4](https://github.com/antlr/grammars-v4/tree/master/javascript/typescript)
TypeScript grammar, built by [Gale](../package-gale/README.md), with the base
classes its predicates and actions call ported to Wado.

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { Dialect, parse_typescript } from "wado-lang:gale-typescript";

test {
    let result = parse_typescript("const x: number = 1;", Dialect::Ts);
    assert result.diagnostics.is_empty();
}
```

## Dialects

A `.tsx` file reads JSX and a `.ts` file does not; `Dialect::of_path` picks the
dialect by the file's extension. JSX follows the
[JSX specification](https://facebook.github.io/jsx/). In `.tsx`, as in TypeScript,
a `<` where an expression starts opens an element, so a `<T>expr` cast and a
bare `<T>(x: T) => x` are not available there. A generic arrow is spelled
`<T,>(x: T) => x` or `<T extends U>(x: T) => x`.

The lexer chooses between JSX and type parameters before the parser knows
whether a type or an expression comes next. So in `.tsx`, a generic function
type such as `type Id = <T>(x: T) => T;`, which TypeScript accepts, reads as
JSX. Spell its type parameters `<T,>` as well.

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
