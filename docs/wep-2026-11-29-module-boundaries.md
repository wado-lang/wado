# WEP: Module Boundaries — Modules a Module Must Not Reach

## Context

A package's modules form layers, and a layer only stays one if what sits above
it is never read from below. Gale's parser generator is the case in point. Its
emit writes Wado source from plans that lowering settled, and it must never read
the grammar's surface IR, or emit starts deciding again what lowering already
decided. Nothing in the language states that, so Gale states it in a test:
`tests/module_graph_test.wado` reads every module's `use` lines as text, walks
the imports from the emit, and fails on a banned name.

A text walk sees what is written, not what the compiler resolves. It has to be
taught each way of writing an import: a namespace import (`use ir from …`)
passed the first version of Gale's test, and a re-export through another module
or a renamed import still needs its own case. Each package that wants the same
guarantee writes the same walk again.

Visibility does not cover it. `internal` and `pub` say who may see a symbol, and
the module that defines it chooses. Here the module that must not look is the one
with a rule to keep. Lowering has to see the surface IR, and emit must not reach
it, inside one package.

### Other ecosystems

Rules of this kind exist in three forms.

- The defining side declares who may see it, and the compiler or the build
  enforces it: Go's `internal/` directories, Rust's `pub(in path)`, Java's
  `module-info` `exports` and `requires`, Bazel's `visibility`. None of them
  lets a module refuse a dependency another module offers.
- An external tool checks rules on the using side. Python's import-linter has
  `forbidden`, `layers` and `independence` contracts that also follow indirect
  imports. dependency-cruiser's `forbidden` rules take `reachable` for the
  same. Nx constrains projects by tags, and Go has depguard and go-arch-lint.
  Most read import statements as text, so they share the blind spots above.
  ArchUnit is an exception: it reads Java bytecode, so what it sees is resolved.
- The compiler checks it. Elixir's Boundary library runs as a Mix compiler and
  reports a call into a boundary the caller did not list among its `deps`, or
  into a module that boundary does not `exports`. It allows only direct
  dependencies, so an indirect ban needs a layer in between.

Every one of these states the rules in one place apart from the modules, and the
ones that check resolved references are the ones whose rules cannot be written
around.

## Decision

### A rule names modules, never symbols

A rule says which modules a set of modules must not reach. It cannot name a
symbol. A module that holds both what a layer may read and what it must not is
two modules, and the fix is to split it. A rule that names symbols would let the
module stay mixed and leave its readers to know which half is which.

### Reaching is transitive

A module reaches every module it imports, and every module those reach. A rule
bans the whole path, so a module in between cannot carry what the rule keeps
out. This is why a rule needs no symbols: a re-export, a namespace import and a
renamed import are all imports of the module, and all count.

### The compiler checks resolved imports

The check runs on the module graph the loader resolves, not on source text. An
edge is a `use` of a Wado module in any form, including a generated module and
a `pub use`. A rule applies whenever the compiled program contains a module it
names on the `from` side: a module the program never loads breaks no rule.

A violation is an error. The diagnostic sits on the `use` that starts the path
and lists the modules along it, so the reader sees which import to remove.

### Rules live in the manifest

A package declares its rules in `wado.toml`, so its layers read in one place:

```toml
[[boundary]]
from = ["src/lexer_emit.wado", "src/parser_gen.wado"]
must-not-reach = ["src/ir_surface.wado", "src/lower.wado"]
because = "emit writes from the plans lowering settled, never from the surface IR"
```

- `from` and `must-not-reach` take paths and globs relative to the package root.
  `must-not-reach` may also name another package's module by its specifier, such
  as `core:process`.
- `because` is required. The diagnostic quotes it, so the reason for the rule
  reaches whoever breaks it.
- A rule binds only the package that declares it. A dependency's rules are its
  own, and are checked when that package is built.

## Roadmap

1. `wado-manifest` parses `[[boundary]]` and rejects a pattern that matches no
   module of the package.
2. The compiler checks every rule against the resolved module graph and reports
   a violation with its path, tested from an integration test, since a fixture
   holds no manifest.
3. Gale adopts it. `ir.wado` splits into the vocabulary emit shares with
   lowering (character sets, repeat kinds, actions, options) and the surface IR
   (`Grammar`, the rules, the elements). The two places that rule would break
   are fixed: `LoweredGrammar` holds `LexerRule`s, and `highlight_gen` reads
   one. The emit bans in `tests/module_graph_test.wado` become `[[boundary]]`
   entries.

## Known gaps

- There is no shorthand for a stack of layers, each barred from the ones above
  it. Such a stack is written as one rule per layer.
- The language service does not report a violation while the manifest is being
  edited.
