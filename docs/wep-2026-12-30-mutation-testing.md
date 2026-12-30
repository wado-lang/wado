# WEP: Mutation Testing

Status: draft, not implemented. The [open questions](#open-questions) are not
decided.

## Context

Coverage says which code the tests ran. It cannot say whether a test would
notice that code being wrong: a test that asserts nothing covers all it calls.

Mutation testing asks that. It makes a mutant, a copy of the program with one
small change such as `<=` for `<`, and runs the tests on it. A mutant that a
test fails on is killed. One that passes every test survived, and it may
show a behaviour that no test holds.

Trials in this repository found it worth more than any other way to judge a
[specification that runs](./wep-2026-12-30-specifications-that-run.md): it
turned up missing inputs, undecided behaviour, and code that did nothing. Their
mutants came from a throwaway script that replaced text in one source file at a
time:

- 15 of 164 mutants did not compile, since the script knew no types.
- Every mutant was a compile of its own. The 97 mutants of
  `package-websocket/src/connection.wado`, each tested by two files, took over
  five minutes, and nearly all of it was compiling.
- The script knew its two packages, so nobody else can use it.

### Other tools

[PIT](https://pitest.org/quickstart/mutators/) mutates Java. Its default
mutation operators move a boundary (`<` to `<=`), negate a condition, swap an
arithmetic operator, remove a call that returns nothing, and replace a returned
value. They are chosen to "minimise the number of equivalent mutations that they
generate".

[Stryker](https://stryker-mutator.io/blog/announcing-stryker-4-mutation-switching/)
mutates JavaScript and TypeScript. It once made a copy of the source for each
mutant. It now puts "all mutants into the code simultaneously, but with only one
mutant active at any one time", so the project is built once. This is known as
mutant schemata, and Stryker calls it mutation switching. It then runs "only the
tests that cover a specific mutant".

[Google](https://arxiv.org/abs/2102.11378) shows mutants in code review, only
for lines the change touches and tests cover, and filters out those unlikely to
matter.

## Decision

### `wado test --mutate` runs the tests on mutants

```sh
wado test --mutate package-websocket
```

The tests run once unmutated, and must pass. Then each mutant is run. The report
lists each mutant that survived, by its place, the original and the change. For
example:

```text
survived  src/connection.wado:351:34  >  →  >=
mutants: 80 killed, 3 survived, 1 timed out, 4 not covered
```

| Result      | Meaning                                                |
| ----------- | ------------------------------------------------------ |
| killed      | a test failed                                          |
| survived    | every test that reached the mutant passed              |
| timed out   | a test ran past its limit, which counts as noticing it |
| not covered | no test reached the mutant, so none was run            |

A survivor does not fail the run. No mutation score is printed: a survivor is
read one at a time, and a percentage invites tests written to raise it.

### Every mutant is in one build

The compiler builds the module once, as mutant schemata. Each mutated expression
becomes a choice between the original and its mutants, by the number of the
active mutant, which the runner sets before a test starts. The optimizer cannot
know that number, so it folds no choice away.

The runner starts a fresh component for every test already, so a mutant leaves
nothing in memory for the next. A file it wrote stays, as one does after a
failing test today, so a test that writes files clears them before it starts.

### The compiler makes the mutants

Mutants are planned from the AST, as coverage's regions are, and made where the
types are known. A mutation operator applies only where its result type-checks,
so no mutant fails to compile. `a + b` becomes `a - b` only where the type has a
`Sub` that gives the same type.

The first mutation operators are these:

| Mutation operator  | Original                   | Mutant                     |
| ------------------ | -------------------------- | -------------------------- |
| boundary           | `<` `<=` `>` `>=`          | `<=` `<` `>=` `>`          |
| negated condition  | `==` `!=`, `!c`            | `!=` `==`, `c`             |
| logical connective | `&&` `\|\|`                | `\|\|` `&&`                |
| arithmetic         | `+` `-` `*` `/`, and `+=`… | `-` `+` `/` `*`, and `-=`… |
| boolean literal    | `true` `false`             | `false` `true`             |
| range              | `..<` `..=`                | `..=` `..<`                |
| removed call       | a call statement of `()`   | nothing                    |

The condition of an `if let` or a `while let` chain keeps its `&&`, since a
pattern may bind only there.

### Only the tests that reach a mutant run

The unmutated run records which tests reach each region, as `--coverage` does.
A mutant is run only on the tests that reach its region, and stops at the first
that fails.

### What is not mutated

- `test` blocks: they are the judge.
- What coverage does not measure: `#[coverage(off)]`, regions that lead only to
  `unreachable()`, generated modules, and global initializers.
- An `assert` or a `contract`: it checks the program, as a test does.
- Dependencies and the standard library, unless the run is for them.

### A mutant that does not end

A mutant can loop for ever. Its limit follows from the time the same test took
unmutated, not from the test's own timeout, which would cost seconds for each.

## Open Questions

### How is an equivalent mutant recorded?

An equivalent mutant changes nothing a test could observe, and no tool can tell
all of them apart from survivors. Someone reads each one, and the next run
should not show it again. A mark in the source is read beside the code, and
clutters it. A baseline file keeps the source clean, and goes stale as lines
move.

### Can a run cover only what a change touches?

A whole package may take long, and a change to it touches few lines.
[`wado test --since`](./spec-testing.md#what-a-change-reaches) finds the packages
a change reaches, which is wider than the lines it touches. With `--mutate` it
could keep only the mutants on those lines, or the caller could name files.

## Roadmap

1. The mutant plan and the build that holds every mutant, for the boundary,
   negated condition and logical connective operators. Done when the mutants of
   one package run from one compile, and each result agrees with compiling that
   mutant alone.
2. The runner: `--mutate`, only the tests that reach a mutant, the time limit,
   and the report. Done when `package-websocket` and `package-unidiff` need no
   script.
3. The other mutation operators. Each stays only if its survivors in this
   repository's packages are mostly not equivalent.
4. The rules move to [Testing](./spec-testing.md).

## Known Gaps

- The compiler itself is Rust, so this does not judge the rules in `rules/`
  against it.
- A module that holds every mutant is larger and slower than the original. By how
  much is not measured.
