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
wrong thing to look for. Emit holds a surface `LexerRule` without naming it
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
`internal("./lower/**", "./g4/**")` is visible to the modules those paths match
and to the file that declares it, and to no other.

```wado
internal("./lower/**", "./g4/**") struct LexerRule { … }
```

A path is relative to the declaring file, as a `use` path is, and may hold
globs. It names modules of the declaring package only, since an `internal` item
never leaves its package.

The ladder gains a rung between the file and the package:

| Keyword              | Reach                                   |
| -------------------- | --------------------------------------- |
| (none)               | The defining file                       |
| `internal("./p", …)` | The defining file and the modules named |
| `internal`           | Every module of the package             |
| `pub`                | Other packages                          |

One path-scoped reach is narrower than another when the modules it names are a
subset of the other's.

A path that matches no module draws a warning, not an error. It may be a typo,
or a layer not written yet, and an error would stop the build in the middle of
that work, as the unused diagnostics are warnings for the same reason.

### `#![internal("<path>", …)]` bounds a whole module

A module attribute bounds every item in the module at once, so a module that
holds one layer states it once. Each item's reach is the narrower of its own
modifier and the module's bound. A `pub` or `export` item in such a module is
an error, since it claims a reach the module never gives it.

```wado
#![internal("./lower/**", "./g4/**")]

internal struct Grammar { … }   // reaches ./lower/** and ./g4/** only
```

### The signature rule does the rest

The existing rule that a signature names nothing less visible than the item
applies to path-scoped reaches unchanged. A function in lowering cannot return
a `LexerRule` to emit, and a struct emit can read cannot hold one in a field
emit can read. So a path-scoped item cannot reach a module outside its paths by
name or as a value, through any number of modules in between.

### No rule bans what a module may reach

A ban written on the using side ("emit must not reach the surface IR") was the
alternative. It is not adopted. It is a second concept beside visibility, a new
module escapes it until someone adds it to the rule, and it judges imports
rather than values: it fails a module that only imports a helper which uses the
surface IR privately, and it passes a value of a banned type that arrives
through a signature. Path-scoped visibility has none of these, because the
defining side declares it and the signature rule checks it.

## Roadmap

1. The compiler parses and resolves `internal(…)` and `#![internal(…)]`,
   enforces them at every name, and extends the signature rule to them, tested
   from e2e fixtures. The rules go into
   [Visibility](./spec-modules.md#visibility).
2. `wado query reach [dir]` lists a package's path-scoped items and module
   bounds, the modules each path matches and the paths that match none.
   `--symbol <notation>` lists the modules one item reaches. `--json` gives the
   same as data, and the language service reuses it.
3. Gale adopts them. `ir.wado` splits into the vocabulary emit shares with
   lowering (character sets, repeat kinds, actions, options) and the surface IR
   (`Grammar`, the rules, the elements), which takes a module bound. The places
   the bound rejects are fixed, `LoweredGrammar`'s lexer rules and
   `highlight_gen`'s `LexerRule` among them. The emit tests in
   `tests/module_graph_test.wado` are deleted.

## Known gaps

- A dependency of another package cannot be bounded this way, such as keeping
  `core:process` out of a layer.
