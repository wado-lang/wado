# Firebrand Development Guide

Firebrand searches Rust and Wado declarations by name, owner, signature and doc
comment, exactly or fuzzily, for a coding agent to call instead of grep. The
`wado-package-standard` skill says where each kind of file goes.
[README.md](./README.md) is the user manual.

## Architecture

Firebrand has four parts: a language adapter per language, the extraction, the
search and the CLI.

- An adapter parses a file with its Gale parser, and describes its grammar's
  node kinds to the extraction.
- The extraction reads the declarations off the nodes and tokens alone, so the
  two languages share it. Whatever the lexer can tell is read from the tokens
  rather than the text.
- The search ranks the declarations against a query. A query shaped as a
  symbol is resolved by name, owner and module path instead.
- The CLI chooses the files and caches each one's declarations.

## Running tests

```sh
wado test package-firebrand
```

`tests/extract_test.wado` compiles both parsers, so it is slow to build. A test
of the search alone goes in `tests/search_test.wado`, which builds
declarations by hand and compiles in seconds.
