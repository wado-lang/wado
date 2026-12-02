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

The grammar's actions are written in Wado, restating upstream's Dart members:
the lexer's brace-level stack that ends an interpolation, and the parser's
stack of whether `await` and `yield` are keywords. Every change from upstream
is marked `LOCAL:`, with the reason.

## Running tests

```sh
wado test package-gale-dart
```
