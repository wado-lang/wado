# A Discarded `Result` Is Warned

This is a proposal: nothing here is implemented, and the question at the end
is open.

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

Other languages answer the same question in three ways:

- Rust marks `Result` `#[must_use]`, and `unused_must_use` warns about every
  statement that drops one.
- Swift warns about every unused result, and a function opts out with
  `@discardableResult`.
- Go has no such type, so `go vet` learns one API at a time. Go 1.28 adds
  `scannererr` and `sqlrowserr`, one for `bufio.Scanner` and one for
  `sql.Rows`.

## Decision

The `unused_results` lint warns about a statement whose expression has type
`Result<T, E>`, or a newtype over it, and whose value nothing takes.

```wado
save();              // warns: the error is lost
save()?;             // handled: the caller gets it
save().unwrap();     // handled: a failure traps
let _ = save();      // discarded on purpose
```

`let _ = …` is the way to discard one on purpose. The language has it already,
and the standard library and the packages use it for this.

A block, `if` or `match` in statement position discards what its branches
produce, so the lint reports the branch's expression rather than the whole
statement. A block whose value something takes discards nothing, whether or not
its last expression ends in `;`.

`#[allow(unused_results)]` waives it on whatever encloses the statement, as it
does for the other lints. A generic body is judged once, as it is written, so a
value of type `T` is not reported where `T` turns out to be a `Result`.

### Only `Result`

An `Option` is not reported. `None` is an answer rather than a failure, and
`stack.pop();` is ordinary code. `bool` is left out for the same reason:
`set.insert(x);` is.

There is no attribute that puts another type or function under the lint. A type
whose loss is a mistake for another reason, such as the `AsyncCall<T>` of
[the concurrency surface](./wep-2026-12-07-concurrency-surface.md), has rules of
its own about what counts as handling it.

## Open question

Whether the lint should be an error. A warning is proposed because a program
that discards a `Result` is still well defined.

## Roadmap

- [ ] Count what the lint reports in the standard library, the packages and the
  examples, and fix each one.
- [ ] The lint, with a section in [Diagnostics](./spec-diagnostics.md).
