# gale-dart Development Guide

Dart as a package: the Dart SDK's spec grammar and the parser Gale builds from
it. The `wado-package-standard` skill says where each kind of file goes.
[README.md](./README.md) is the user manual; Gale's own rules are in
[`package-gale/AGENTS.md`](../package-gale/AGENTS.md).

## Architecture

The library holds the Kiln clause that generates the parser from the grammar.
A consumer imports `wado-lang:gale-dart`; a second clause on the grammar in
another package is an error. `src/verified.wado` holds the other one, under
`prediction: "verify"`, for `tests/verify_test.wado`; a compilation reaches
one of the two, never both.

The Dart SDK decides what Dart is, and upstream's `Dart.g4` comes second.
Where the two disagree on whether a form parses or on the tree it gets,
`Dart.g4` follows the SDK. Run the
[SDK release](https://dart.dev/get-dart/archive) as a black box: `dart analyze`
says whether a form parses, and `dart run` shows how it groups. Once upstream
fixes such a rule, take upstream's at once.

The member blocks restate upstream's Dart in Java, which Gale translates and
the ANTLR4 jar compiles, so the jar runs the shipped grammar as the oracle: the
lexer's brace-level stack that ends an interpolation, and the parser's stack of
whether `await` and `yield` are keywords. Every change from upstream is marked
`LOCAL:`, with the reason.

## Running tests

```sh
wado test package-gale-dart
```
