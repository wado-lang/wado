# WEP: Mutation Testing

Status: adopted, not implemented yet.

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

### What a survivor asks for

The cause of a survivor says what to do:

| Cause                                         | What to do                                       |
| --------------------------------------------- | ------------------------------------------------ |
| no test gives the input that shows it         | add the input or the test                        |
| the behaviour is not decided                  | a person decides it, and a test states it        |
| the code does nothing, or is looser than true | delete the code, or tighten it                   |
| the specification leaves that part out        | say in the specification that it leaves this out |
| the code is right, and so is the mutant       | nothing                                          |

The third and the last are equivalent mutants: they change nothing a test could
observe. One in loose code goes away with the looseness. `package-unidiff` read
the first digit of a three-digit octal escape as `c <= b'7'`. An escape is one
byte, so that digit is at most 3, and no test told `<` from `<=`. With
`c <= b'3'` as the bound, the same mutation is killed.

One in code that is right stays. In `if a > b { return a; } return b;`, `>=`
gives the same answer, and the code is not rewritten to please the tool.

Nothing records an equivalent mutant. A mark in the source would go on a whole
function, since an attribute cannot go on part of a condition, and would hide
the function's other mutants too. A baseline file goes stale as lines move.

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

### `--since` keeps the mutants on changed lines

```sh
wado test --mutate --since origin/main
```

[`--since`](./spec-testing.md#what-a-change-reaches) finds the packages a change
reaches. With `--mutate`, only the lines the change adds or replaces are mutated.
This is the run for a change under review, and a run without `--since` is for a
whole package. A change to tests alone has no line to mutate, so it is
judged by a run without `--since`.

### What is not mutated

- `test` blocks: they are the judge.
- What coverage does not measure: `#[coverage(off)]`, regions that lead only to
  `unreachable()`, generated modules, and global initializers.
- An `assert` or a `contract`: it checks the program, as a test does.
- Dependencies and the standard library, unless the run is for them.

### A mutant that does not end

A mutant can loop for ever. Its limit follows from the time the same test took
unmutated, not from the test's own timeout, which would cost seconds for each.

## Roadmap

1. The mutant plan and the build that holds every mutant, for the boundary,
   negated condition and logical connective operators. Done when the mutants of
   one package run from one compile, and each result agrees with compiling that
   mutant alone.
2. The runner: `--mutate`, only the tests that reach a mutant, the time limit,
   and the report. Done when `package-websocket` and `package-unidiff` need no
   script.
3. `--mutate --since`. Done when a run on a branch mutates the lines it adds or
   replaces, and no others.
4. The other mutation operators. Each stays only if its survivors in this
   repository's packages are mostly not equivalent.
5. The rules move to [Testing](./spec-testing.md).

## Known Gaps

- An equivalent mutant in code that is right is reported by every run, as `>=` in
  the `max` of `u128` would be.
- The compiler itself is Rust, so this does not judge the rules in `rules/`
  against it.
- A module that holds every mutant is larger and slower than the original. By how
  much is not measured.
