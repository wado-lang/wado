# Firebrand Development Guide

Firebrand searches Rust and Wado declarations by name, owner, signature and doc
comment, exactly or fuzzily, for a coding agent to call instead of grep. The
`wado-package-standard` skill says where each kind of file goes.
[README.md](./README.md) is the user manual.

## Architecture

A language adapter parses a file with its Gale parser and hands `decls` the
parse's `walk`, which copies the tree's nodes and tokens into `Nodes`. A
`Grammar`, keyed by that grammar's `NodeKind`, says which node kinds start an
item, are its attributes, declare something, own members, name an `impl`'s
types, name a declaration or hold test code.
`extract` then reads the declarations off the nodes and tokens alone, so the
two languages share it; whatever the lexer can tell, such as where a comment or
a literal ends, is read from the tokens rather than the text. The search
indexes each declaration's words by field and ranks them against the query,
and a query that spells signature punctuation is also matched as a token
pattern. A query shaped as a symbol is matched by name, owner and module path
instead, and falls back to the search only when it names nothing. The CLI lists the files through Git and keeps each file's
declarations in a cache keyed by its size and modification time.

## Running tests

```sh
wado test package-firebrand
```

`tests/extract_test.wado` compiles both parsers, so it is slow to build. A test
of the search alone goes in `tests/search_test.wado`, which builds
declarations by hand and compiles in seconds.
