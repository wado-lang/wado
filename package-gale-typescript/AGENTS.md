# gale-typescript Development Guide

TypeScript as a package: the grammars-v4 TypeScript grammar, the base classes
its predicates and actions call, ported to Wado, and the parser Gale builds
from them. The `wado-package-standard` skill says where each kind of file goes.
[README.md](./README.md) is the user manual; Gale's own rules are in
[`package-gale/AGENTS.md`](../package-gale/AGENTS.md).

## Architecture

`src/grammar.wado` holds the Kiln clause that generates the parser from the
grammar, and the library installs the base ports around every parse. A
consumer imports `wado-lang:gale-typescript`; a second clause on the grammar in
another package is an error.

Gale tests itself on this grammar too: its front end parses the `.g4` files by
path, `benchmark/gale_gen` times the generator on them, and
`package-gale/tools/oracle_typescript.wado` compares this package's tree for a
whole file with the ANTLR4 jar's. A Gale change runs
`wado test package-gale-typescript` as well as `wado test package-gale`.

A change to the grammar from upstream is marked `LOCAL:` beside the rule, with
the reason.

## The Base Ports

The Java base classes under `tools/java/` are the twins of the Wado ports in
`src/lib.wado`, so `antlr4_oracle.wado --super` runs ANTLR4 against the base
class Gale runs against. Edit both or neither. The Java lexer base reads the
dialect from the system property `typescript.jsx`, which
`oracle_typescript.wado` sets from the file's extension.

## Running tests

```sh
wado test package-gale-typescript
```
