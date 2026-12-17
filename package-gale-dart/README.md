# gale-dart

A Dart parser for Wado programs: the Dart SDK's
[spec grammar](https://github.com/dart-lang/sdk/blob/main/tools/spec_parser/dart_spec_parser/Dart.g4),
built by [Gale](../package-gale/README.md). It reads Dart 3: records,
patterns, sealed and extension types, and string interpolation nested to any
depth. Where the grammar is found to disagree with the Dart SDK, it is changed
to parse as the SDK does.

<!-- {"source": "./tests/readme_test.wado"} -->

```wado
use { parse } from "wado-lang:gale-dart";

test {
    let result = parse("void main() => print('hi');");
    assert result.diagnostics.is_empty();
}
```

`parse` returns the generated parser's result: a flat concrete syntax tree
(`result.cst`), the tokens (`result.tokens`), and the diagnostics.
`token_kind_name` and `NodeKind` name the token and node kinds.

## Tools

- `tools/corpus_check.wado` parses a list of Dart files and reports the ones
  that fail. `--tree-hash` adds a hash of each tree, so two builds can be
  compared file by file.
- `benchmark/parse.wado` times the parser on `benchmark/input.dart`.
