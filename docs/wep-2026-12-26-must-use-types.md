# `#[must_use]` Types

## Context

A statement discards the value of its expression, and a discarded `Result`
loses its error. This program runs to its end and reports nothing:

```wado
fn save() -> Result<(), String> {
    return Err("disk full");
}

export fn run() {
    save();
}
```

`unused_variables` does not reach it, since no variable is bound. The type
already says that the call can fail, so the compiler can tell every such
statement apart from one whose value is only a convenience.

`Result` is not the only such type. A program that describes its outcomes with
an `enum` or a `variant` of its own loses a failure the same way.

Other languages answer the same question in three ways:

- Rust marks `Result` `#[must_use]`, and `unused_must_use` warns about every
  statement that drops one. The mark also goes on a function, and the standard
  library carries it on hundreds of them.
- Swift warns about every unused result, and a function opts out with
  `@discardableResult`.
- Go has no such type, so `go vet` learns one API at a time. Go 1.28 adds
  `scannererr` and `sqlrowserr`, one for `bufio.Scanner` and one for
  `sql.Rows`.

## Decision

`#[must_use]` marks a type whose value is a mistake to discard, and the
`unused_must_use` lint warns about a statement that discards one. `Result` is
marked in the prelude.

The rules are in the specification:
[`#[must_use]`](./spec-attributes.md#must_use) and
[the lint](./spec-diagnostics.md#the-unused_must_use-lint).

### Types, Not Functions

The mark goes on a type declaration alone. Whether a value may be dropped is
part of what the type means, so its author says it once, and every function
returning the type follows. A mark on a function would ask each author to
decide for each function, and a function whose author did not would be missed in
silence.

### Only `Result` in the Standard Library

`Option` is not marked. `None` is an answer rather than a failure, and
`stack.pop();` is ordinary code. `bool` is left out for the same reason:
`set.insert(x);` is.

### A Warning

A program that discards a `Result` is still well defined, so the lint warns
rather than refuses. `let _ = …` discards a value on purpose: the language has
it already, and the standard library and the packages use it for this.

## Roadmap

- [x] The attribute, the lint, and `Result` marked.
- [x] The repository's own code reports none.

## Known Gaps

- A generic body is judged once, as it is written, so a statement discarding a
  `T` is not reported where `T` is a `Result`.
