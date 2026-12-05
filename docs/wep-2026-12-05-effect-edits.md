# Effect Edits — Adding the Missing and Removing the Unused `with`

## Context

Every function declares its effects, and nothing is inferred from the body.
The checker already reports a call whose callee demands an effect the caller
does not hold (`MISSING_EFFECT`). The fix is mechanical, but it rarely stops at
one function: the caller now demands the effect too, so its callers need it,
up to a test, an `export fn` or a trait method's contract. Nothing reports the
opposite fault, a `with` entry nothing in the body needs, so declarations only
grow.

The language service has no code actions, and `wado query` only reads.

## Decision

### The `unused_effects` lint

A warning on an entry of a function's `with` clause that no demand of its body
needs. That covers an entry no call, operation or installed handler needs, and
one another entry already implies (`Stream` beside `Stdout`). The lint reads
each callee's declaration as written, so it judges the function alone, as
every diagnostic judges the source as written. `#[allow(unused_effects)]`
waives it. It is an unused lint, so the language service fades the entry.

It judges only an entry the body can judge, which leaves out:

- a trait method's clause, which binds every impl, and an operation of an
  `interface` or `resource`;
- an effect parameter (`E`, `_`), whose members are unknown;
- an `#[ambient]` argument, which waives a declaration rather than making one;
- a module outside the unit being edited (the standard library, a dependency).

The unit is the workspace enclosing the file, the package where no workspace
does, and the file alone where no package does. The fix below removes only an
entry the lint judges, and adds only to a function in the unit that is neither
a trait method nor an operation.

`pub` and `export` functions are judged like any other. Narrowing a public
declaration is a change a caller across a package boundary sees, and the fix
below edits those callers in the same run.

### One checker, two answers

The checker that reports `MISSING_EFFECT` also records, for each entry of a
clause, whether a demand used it. An entry nothing used is `unused_effects`.
Neither answer comes from a second walk of the body.

### The fix

Given the unit, the fix computes the judged entries of each function as the
least fixpoint of what its body demands. Each function starts with its judged
entries emptied and every other entry kept (an effect parameter stays, and
`with _` is never removed), the checker runs with those declarations, and every
reported missing effect is added to the function it names, until no run adds
one. An entry the function already writes stays when it covers a demand, so
`with Stdout` is kept rather than replaced by the `Stream` it implies. A
missing effect the function's own clause cannot answer is reported, not
edited:

| Fault                                                    | Edit                                    |
| -------------------------------------------------------- | --------------------------------------- |
| A call demands an effect the caller does not hold        | add it to the caller                    |
| An installed handler's methods perform it                | add it to the function installing it    |
| The callee's trait leaves its effects to the impl        | add `with _`                            |
| A function value performs more than its `fn` type allows | none: the slot's type is where it fails |
| An impl method needs more than its trait method declares | none: the trait is the contract         |

The added name is the one the module gives the effect. Where the module does
not see it, the fix adds it to the `use` that imports from the effect's module,
or writes a new `use`.

The edit keeps the clause's order and appends. `with A` plus `X` becomes
`with (A, X)`, a row of one drops its parentheses, and an empty row drops the
clause. The parser records the span of the whole clause for this.

### `wado edit`

A new subcommand, for edits that follow the syntax and semantics rather than
the text. `wado query` stays read-only. Rename and extraction come later as
other actions of `wado edit`.

```sh
wado edit effects [PATH] [--json] [--apply]
```

`PATH` is a file or directory, the current directory by default. The run covers
the unit enclosing it, so a `pub` function's callers in another package of the
workspace are edited with it.

Without `--apply`, it prints each edit and writes nothing. That is the default
for every tool that edits hand-written source, not a choice of this one. With `--apply`, it
writes, under these conditions:

- An error other than a missing effect stops the run before any write, since a
  partial analysis computes a wrong fixpoint.
- Every edit is computed first. Then every file to be edited is checked against
  the hash of what was read, all before the first write, and one that changed
  stops the run with nothing written.
- Each file is then replaced whole by rename, so a reader never sees half a
  file. Two things this does not cover: a file changed between the check and
  its rename loses that change, and a write that fails leaves the files
  replaced before it. Version control is the recovery for both, and the run
  names every file it wrote.
- After writing, the workspace is checked again. A `MISSING_EFFECT` or
  `unused_effects` left in an edited function is a defect of the fix, and the
  run reports it.
- A second run edits nothing.
- A fault the table above leaves unedited is printed, and the run exits
  non-zero.

### The language service

`textDocument/codeAction` offers three actions, computed from the snapshot on
each request:

- `quickfix` on a `MISSING_EFFECT` diagnostic: add the effect to that function
  alone, and its `use` where needed.
- `quickfix` on an `unused_effects` diagnostic: remove that entry.
- `source.fixAll.wado.effects`: the workspace fixpoint, as one `WorkspaceEdit`
  over every file it touches.

The playground reaches the same through the engine.

## Roadmap

- [ ] Record which clause entry each demand used, and report `unused_effects`
  with e2e fixtures, lifting the note in `spec-diagnostics.md`.
- [ ] Record the span of a function's whole `with` clause.
- [ ] The fixpoint solver in `wado-compiler`, with the name an effect has in a
  module.
- [ ] `wado edit effects`, with integration tests of the dry run, `--apply`,
  a changed file and a second run.
- [ ] `textDocument/codeAction` with the three actions.
