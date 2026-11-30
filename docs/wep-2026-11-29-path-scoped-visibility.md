# WEP: Path-Scoped Visibility — `internal("./path")`

## Context

A package's modules form layers, and a layer only stays one if what sits above
it never reads the layers below it. Gale's parser generator is the case in
point. Its emit writes Wado source from plans that lowering settled, and it must
never read the grammar's surface IR, or emit starts deciding again what lowering
already decided. Nothing in the language states that, so Gale states it in a
test: `tests/module_graph_test.wado` reads every module's `use` lines as text,
walks the imports from the emit, and fails on a banned name.

A text walk sees what is written, not what the compiler resolves. It has to be
taught each way of writing an import: a namespace import (`use ir from …`)
passed the first version of Gale's test, and a renamed import or a re-export
through another module each needs a case of its own. A banned name is also the
wrong thing to look for. Emit reads a surface `LexerRule` without naming it
when another module hands one over, and Gale's GIR does exactly that:
`LoweredGrammar` carries the lexer rules in a public field.

`internal` reaches the whole package, so it cannot say that lowering may read
the surface IR and emit may not.

### Other ecosystems

- The defining side declares who may see it, and the compiler enforces it: Go's
  `internal/` directories, Rust's `pub(in path)`, Java's `module-info`
  `exports`. Rust's form names an ancestor module only, so it cannot give two
  sibling layers different access.
- An external tool checks the using side: Python's import-linter, JavaScript's
  dependency-cruiser and Nx, Go's depguard and go-arch-lint. Most of them read
  import statements as text, so they share the blind spots above.
- Elixir's Boundary library runs as a compiler pass and reports a call into a
  boundary the caller did not declare as a dependency.

## Decision

### `internal("<path>", …)` reaches only the modules it names

`internal` takes an optional list of paths. An item declared
`internal("./lexer_lower.wado", "./g4/**")` is visible to the modules those
paths match and to the file that declares it, and to no other.

```wado
internal("./lexer_lower.wado", "./g4/**") struct LexerRule { … }
```

A path is relative to the file it is written in, as a `use` path is. Its
leading `./` and `../` components name the directory it starts from, and the
rest is a [path pattern](./spec-packages.md#path-patterns) matched below that
directory, the syntax the manifest's `members` and `[test].exclude` take: `*`
stays inside a component, and `**` spans directories. So `"../tests/**"` names
every module under the parent's `tests`, and a `..` after the first other
component is malformed, as it is in any path pattern. A path without a `*`
names one file. It is
matched against the modules of the declaring package, as
[The Modules of a Package](./spec-packages.md#the-modules-of-a-package) lists
them, whatever a given compile loads. It names nothing outside that package,
since an `internal` item never leaves it.

A reach is therefore a set of the package's modules, and every comparison below
compares sets. A module may be any file a `use` reads, whatever its extension,
so the sets are compared over every path. A path holds at most four names after
its first `**`: comparing sets of patterns costs time exponential in them, and
a layout needs one or two. [Visibility](./spec-modules.md#visibility) says a module has no
privacy of its own beyond its file, so there is no `pub(crate)` /
`pub(super)` family, and that sentence changes. No enclosing module narrows an
item still. A path-scoped reach lists the modules it admits instead.

The ladder gains a rung between the file and the package:

| Keyword              | Reach                                   |
| -------------------- | --------------------------------------- |
| (none)               | The defining file                       |
| `internal("./p", …)` | The defining file and the modules named |
| `internal`           | Every module of the package             |
| `pub`                | Other packages                          |

One reach is narrower than another when its set is a subset of the other's.

A test module is a module of the package like any other, so a bound admits it
only when a path names it, as it would any module (`"../tests/**"`). Naming the
tests costs the build nothing: a test never enters what the package builds.

A path holding no `*` that names no file draws a warning, not an error: it is a
typo, and an error would stop the build in the middle of the work, as the unused
diagnostics are warnings for the same reason. The compiler asks the host whether
that one file exists, which it can already do. A pattern that matches nothing
is not diagnosed by the compiler, since telling would take a listing of the
package's files, which the host does not offer. A layer not written yet is
also the likelier reading of one. `wado query reach` reports such patterns
instead.

A reach whose bound and modifier together admit nothing beyond the declaring
file also draws a warning: the item is private in all but name.

`core:` and `wasi:` follow the same rule with no exception, by their paths
inside the standard library, so one rule decides every reach.

### `#![internal("<path>", …)]` bounds a whole module

A module attribute bounds every item in the module at once, so a module that
holds one layer states it once. An item is bounded by both its own modifier and
the module's bound, so its reach is the intersection of the two sets. A `pub`
or `export` item in such a module is an error, since it claims a reach the
module never gives it.

```wado
#![internal("./lower.wado", "./lexer_lower.wado", "./g4/**")]

internal struct Grammar { … }   // reaches the three paths only
```

### Re-exports narrow as before

A `use` with a visibility modifier may narrow what it names but never widen it,
and that rule compares sets too. `internal("./p") use { x } from "M"` is a
re-export at a path-scoped reach, valid where its set lies inside `x`'s.

### The signature rule does the rest

The existing rule that a signature names nothing less visible than the item
applies to path-scoped reaches unchanged. A function in lowering cannot return
a `LexerRule` to emit, and a struct emit can read cannot hold one in a field
emit can read. So a module outside the paths cannot name a path-scoped type,
and cannot read a value of one, however many modules lie in between.

What it can do is carry one it cannot open: a struct whose field it may not
read, a value passed through a generic function, a closure that captured one.
That is not a leak of the layer. The module never sees inside the value, and
whatever reads it runs in code the paths admit.

### No rule bans what a module may reach

A ban written on the using side ("emit must not reach the surface IR") was the
alternative. It is not adopted. It is a second concept beside visibility, a new
module escapes it until someone adds it to the rule, and it judges imports
rather than values: it fails a module that only imports a helper which uses the
surface IR privately, and it passes a value of a banned type that arrives
through a signature, whose fields the module then reads. Path-scoped visibility
has none of these, because the defining side declares it and the signature rule
checks it.

## Roadmap

1. Done: the specification defines Wado's path patterns in one place
   ([Path Patterns](./spec-packages.md#path-patterns)), and every rule that
   takes one refers to it rather than restating it. They have no `?`, no
   bracket expression and no escape, so the toolchain matches them itself
   rather than through a general glob library.
2. Done: the compiler parses and resolves `internal(…)` and
   `#![internal(…)]`, enforces them at every name, and extends the signature
   rule to them, tested from e2e fixtures. The rules are in
   [Path-Scoped Reach](./spec-modules.md#path-scoped-reach).
3. Done: `wado query reach [dir]` lists a package's path-scoped declarations
   and module bounds, the modules each admits, the modules among them that use
   it and those that do not, and the paths that match no module.
   `--symbol <notation>` lists what bounds one declaration, `--from <module>` the ones that
   admit that module, and `--json` gives the same as data. Still open: the
   language service reuses it.
4. Gale adopts them. Done: the vocabulary emit shares with lowering
   (character sets, repeat kinds, actions, options, `Visibility`) is split out
   of `ir.wado` into `ir_vocab.wado`. Every module but the library API and the
   runtime is `internal`. `lower.wado`, `lexer_lower.wado`, `codegen.wado` and
   `gen_source.wado` are bounded to their callers, so emit cannot call into
   lowering. `LoweredGrammar`'s lexer rules are scoped to lowering, and
   `highlight_gen` reads the token table instead. Still open: the module bound
   on the surface IR (`Grammar`, the rules, the elements), and with it deleting
   the emit tests in `tests/module_graph_test.wado`, which the bound would
   state. Under the signature rule, that bound reaches every item that names a
   surface type: about 200 items in 27 modules, several of which emit imports
   from.

## Known gaps

- A generated module has no source path of its own, and how a path names one is
  not decided. Nothing needs it yet.
- A dependency of another package cannot be bounded this way, such as keeping
  `core:process` out of a layer.
- `wado query reach` does not list a path-scoped re-export
  (`internal("./p") use { x }`), so nothing reports which modules import
  through one.
- Comparing two reaches can take time exponential in their patterns. The bound
  on names after `**` covers deep `**` chains only. Many patterns of the form
  `"./*a*zzz…"`, `"./*b*zzz…"`, … still slow a compile: ten of them take seconds.
