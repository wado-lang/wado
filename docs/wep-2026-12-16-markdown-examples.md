# WEP: Markdown Examples Quote Tested Files

## Context

A package's `README.md` and its other Markdown teach by example, and nothing
checks those examples. `wado test` compiles and runs the package's Wado files
but never reads its Markdown, so an example can name a function that does not
exist, pass the wrong type, or assert what does not hold. A review found four
such examples in this repository's package READMEs at once: a parse asserted to
succeed on input its grammar rejects, a `&String` passed where a `String` is
taken, a `use` missing, and a function value of the wrong type.

The specification is held to its examples already.
[WEP: Spec Examples Quote Fixtures](./wep-2026-09-26-spec-examples.md) makes
every `wado` block in `docs/spec-*.md` a quotation of an e2e fixture or a source
file, and `mise run check-spec-examples` checks the quotation. That check is
this repository's own tool: it reads paths under `wado-compiler/tests/fixtures`
and runs from `mise`, so no other package and no user of `wado` can hold their
Markdown to it. Its own known gaps include that a `source` quotation is held to
its file alone, with nothing asking that the file is compiled.

### How other ecosystems hold their examples

Two approaches exist. One runs the example itself:

| Ecosystem          | What runs                                                           | Command                                           |
| ------------------ | ------------------------------------------------------------------- | ------------------------------------------------- |
| Rust               | Each doc comment example, and a README included as the crate's docs | `cargo test`, by default                          |
| Deno               | Each code block of JSDoc and Markdown, type-checked and evaluated   | `deno test --doc`                                 |
| Elixir             | The `iex>` examples of a module a test file names with `doctest`    | `mix test`                                        |
| Python             | The `>>>` examples of the files a glob names                        | `pytest --doctest-glob`                           |
| Julia (Documenter) | Each `jldoctest` block                                              | the documentation build, or `doctest` from a test |

The other keeps the code in a source file and the document refers to it:

| Ecosystem       | How the document refers to the code                                                 | What holds the code                           |
| --------------- | ----------------------------------------------------------------------------------- | --------------------------------------------- |
| Go              | `godoc` renders an `Example` function, whose `// Output:` comment the test compares | `go test`                                     |
| Swift (DocC)    | `@Snippet(path:)` names a file under `Snippets/`, inserted when the docs are built  | `swift build`                                 |
| mdBook, Sphinx  | `{{#include}}` and `literalinclude` insert a file's lines when the book is built    | the project's own build and tests             |
| Dart (dart.dev) | `<?code-excerpt "path (region)"?>` precedes a copy of a source region               | a separate tool refreshes and checks the copy |

Where the code is run, the test command runs it. Where a document refers to a
file, the build inserts it, so no copy exists to drift, except in Dart's site,
whose copy a separate tool keeps in step. A README is read as written, on a
forge or a registry page, so it holds a copy, as Dart's pages do.

## Decision

`wado test` holds a Markdown example that names the file it quotes, as the
specification's checker does, and also requires that the run compiles that
file.

### The rule

1. A ` ```wado ` block in a Markdown file the run reads, the package's
   `README.md` included, may name a source file in an HTML comment directly
   before it:

   ````markdown
   <!-- {"source": "./tests/parse_test.wado"} -->

   ```wado
   let result = parse(&"fn main() { let x = 1; }");
   assert result.ok();
   ```
   ````

2. The path is relative to the Markdown file and stays inside the package.
3. The named file contains the block verbatim: its lines, in order and
   contiguous, each shifted by one indentation prefix shared by all of them. A
   blank line matches a blank line. This is the specification's match.
4. The named file is one this run of `wado test` compiles.

Every `wado` block of a package's `README.md` names a file. A README is the
page a user reads first, on a forge or a registry, and an example there that
does not compile costs the most. In any other Markdown file, a block that names
nothing is not checked.

A comment whose body does not open with `{` names nothing. One that does names a
file: it holds exactly `source`, and anything else (a body that does not parse,
another key, a `source` that is not a string) is an error, so a misspelled key
is caught rather than read as no reference.

A run reads a `*.md` file exactly where it would compile a `*.wado` file at the
same path: discovery's walk, a path named on the command line, `--filter` and
`[test].exclude` select both alike. Rule 4 then holds as written, so a block
whose named file the run does not compile fails, whatever left that file out.
A Markdown file in no package has no package for rule 2 to keep its path
inside, so the run does not read it.

A block that breaks a rule is a failure of the run, reported at the Markdown
file and the line of its opening fence, beside the failures of the tests.

### Why in `wado test`

Rules 1 to 3 need only the Markdown and the files on disk; a separate command
could check them, as Dart's tool does. Rule 4 needs to know what the run
compiles, and `wado test` holds that list before it compiles anything, so the
check costs a path lookup and a substring match, and adds no compilation.

Rule 4 closes, for packages, the gap the specification's `source` leaves open:
a quoted file that nothing compiles. A compiled file is not a run line: the
quoted lines may sit in a function no test calls.

### What follows from the rule

- A sketch in a README, with `...` placeholders or a shape no file holds, is a
  ` ```text ` block. Elsewhere it may stay a `wado` block that names nothing.
- A package whose README holds a `wado` block that names nothing fails
  `wado test`, until the block names a file or becomes ` ```text `.
- A block shows statements as a function body holds them, as the cheatsheet
  does; it needs no `fn main` around it, since the named file supplies one.
- A block that shows its `use` lines quotes its file from the top, so it holds
  the `test` its statements sit in too: a `use` and a statement are never
  contiguous lines of one file.
- A block shows its code as `wado format` writes it, since the formatter
  rewrites the named file and the block must follow.
- A rename that edits a quoted file makes the same edits on the lines a block
  quotes, so the block still quotes the file: rule 3 maps each line of the
  block to one line of the file. `wado edit rename` and the `wado lsp` rename
  both do. A block that names no file, or no longer quotes it, has no such map,
  so the rename leaves it and warns where it spells the old name.
- A README example imports the package by its name, as a user does. A test of
  the package reaches that name through a `[dev-dependencies]` entry on the
  package itself, `{ path = "." }`.
- The specification keeps its own checker, and the two are not merged. The e2e
  fixtures it quotes run under the compiler's own harness, not `wado test`, so
  rule 4 has no run to ask; and its `fixture` reference reads that harness's
  conventions, `__DATA__` and helper modules. Its `source` is a path from the
  repository root, which has no package to be relative to; here `source` is
  relative to the Markdown file, as a link in it is.

## Roadmap

1. Read the `wado` blocks and the comment before each in the Markdown files
   `wado test` reads, with the specification's match, and report each failure
   at its fence. Finished when a test of the CLI fails a block for each rule,
   a README block that names nothing among them, and passes a block that keeps
   them all.
2. Name the file each `wado` block of this repository's package READMEs quotes,
   in the change that lands the first item, so no package fails. Finished when
   every such block names one, or is ` ```text ` if it is a sketch.

## Known gaps

- A compiled file is not a run line. `wado test --coverage` knows which lines
  ran, and nothing asks it whether the quoted ones did.
- `wado format` rewrites a quoted file and leaves the block that quotes it, so
  a formatting change to the file fails the block until it is copied again.
- A fence is found whatever its indentation, with no list or block quote
  around it tracked, so a ` ```wado ` line shown as text inside an indented
  code block reads as a block (#3094).
- A rename edits a package's Markdown and nothing outside it, so the blocks of
  `docs/spec-*.md` keep the old name wherever they quote a file it renames.
- A package's own tests reach the package by its name only through a
  `[dev-dependencies]` entry naming the package itself. Every package whose
  README imports it carries that entry.
