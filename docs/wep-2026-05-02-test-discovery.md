# WEP: Test Discovery

## Context

`wado test` walks a project for test files, compiles them under the `test`
world, and runs the test blocks they declare. The walker did not have a
formal definition: there were no rules for `.gitignore`, submodules, hidden
files, package boundaries, or per-package configuration. Real projects (this
repo included) accumulate fixture trees and nested packages that need
explicit expression, and discovery has to behave the same way across
sub-packages so that conventions don't silently diverge.

This WEP defines how `wado test` discovers files, what it does with them,
and how the result is reported.

## Decision

### Discovery scope

Walk the project root for `*.wado` files. Skip:

- Entries matched by `.gitignore` (and ancestor `.gitignore`s, with the same
  semantics git applies — last matching rule wins, directory-only patterns
  end in `/`, negation with `!`, `**` for multi-segment wildcards). The
  parser is in-process; no `git` binary is required.
- Directories listed in the project's `.gitmodules`.
- Dot-prefixed files and directories (`.git`, `.vscode`, ...).
- Subtrees rooted at a nested `wado.toml`. Each such directory is a separate
  package and is visited as its own `wado test` invocation (cargo workspace
  style).
- Entries matched by `[test].exclude` in the package's `wado.toml`.

Symbolic links are followed; cycles are detected by tracking visited
canonical paths.

`#![generated]` files are **not** skipped. Parsing them is required to detect
the attribute, and once parsed there is no reason to stop short of compiling
them — generator regressions become test failures.

### `wado.toml` configuration

```toml
[test]
exclude = [
    "wado-compiler/tests/**",
    "wado-from-idl/tests/**",
]
include = [
    "lib/**/*_test.wado",
]
```

`exclude` is a list of [path patterns](./spec-path-patterns.md) relative to
the package root. The CLI's `--exclude <pattern>` flag (repeatable) is the
converse of `--filter`: after the walk, it drops the files it matches from the
working directory. It prunes no directory, and `include` does not carve a file
back out of it.

`*` honours path separators, so `src/*.wado` matches direct children of
`src/` only. Use `**` to cross directories. As a convenience, `dir/**` also
excludes the bare `dir` entry (otherwise the walker would still descend into
it, since `**` requires at least one trailing path component).

`include` is a list of path patterns that "carve out" files from excluded
subtrees. A file matched by an include pattern is discovered even when it
also matches an exclude pattern, and the walker descends into excluded
directories whenever any include patterns are present (to look for matches
deeper down). Typical use is the stdlib pattern shown above: exclude an
entire `lib/**` source tree because the fragments inside define the prelude
and can't compile standalone, but keep the companion `*_test.wado` files
visible to discovery so they actually run.

### Filter

`--filter <pattern>` (repeatable) is a path pattern, not a regex. A path is
kept when any pattern matches. The pattern is matched against the file's path
from the working directory, and a file outside it is an error.

### World

All discovered files compile under the `test` world. The world is an
entry-point selector — `export fn run` and `export async fn handle` from
other worlds still type-check under `test`, so any `.wado` file is a valid
discovery target regardless of the world it's normally built for.

### Test block execution scope

Only test blocks declared in the **entry module** (the file passed to the
compiler) are executed. Test blocks reachable through `use` imports are
compiled but not registered.

This keeps file-by-file discovery from multiplying test executions by the
number of importers each test-bearing module has, and yields a stable,
source-order test schedule.

### Files without test blocks

Compiled and loaded like any other, so an error in one fails the run on the
compile axis. A file with no test is no reason to skip an optimizer pass or
Wasm validation.

One that another file of the run imports is not compiled on its own. A compile
otherwise instantiates every function of its entry and only the called ones of
what it imports, so an error only an instance shows would pass unseen in an
uncalled function. A compile for the test world therefore judges each module of
its own package as it does its entry. The importer then reports what the file's
own compile would, whichever file a run starts from.

The rule holds only while some compile does answer for the file, which sets its
conditions:

- The importer is itself compiled, or reached from a file that is. Of files that
  only import each other, one is compiled.
- The importer is in the same package. A file declared as a single-file
  dependency is a package of its own.
- The importer is not a `#![TODO]` module, whose expected failure would hide an
  error in what it imports.
- The file names no world by `export(World::name)`, which only its own compile
  holds it to.
- The file was discovered, not named on the command line.

### Reporting

Three axes in the summary:

- **compile**: passed / failed
- **test**: passed / failed
- **todo**: pending / resolved (when `#[TODO]` is in play)

When more than one package ran (the no-args case under sub-package
recursion), each package emits its own three-axis line under a
`=== package: <label> ===` banner, followed by an `=== aggregate ===`
block summing the axes across packages. The packages run at once under one
`--parallel` budget, so each package's block prints when that package finishes.

Any non-zero compile-failed, test-failed, or `todo resolved` count makes the
process exit non-zero.

### Sub-package recursion

When `wado test` is invoked without explicit path arguments, the walker
treats every nested `wado.toml` as a separate package context: the recursion
applies that package's own `[test].exclude`, the per-package summary line is
labelled with the package's relative path, and the parent walk does not
descend into the sub-package's source. Explicit path arguments collapse to a
single root run; sub-package recursion only fires for the project-wide case.

Manifest filters are then resolved by the argument's kind:

- A directory argument honours the nearest enclosing package's
  `[test].exclude`/`include`, even when the directory sits below the package
  root. Those patterns are package-root-relative, so discovery roots the walk
  at the package and keeps only the files under the requested directory:
  `wado test pkg/lib/core` excludes exactly what `wado test pkg` would in that
  subtree.
- An explicit file argument bypasses manifest filtering — naming a file is an
  unambiguous request to run it. (`--exclude` still applies.)

`wado format` expands its path arguments through the same code, naming
`[format]` where `wado test` names `[test]`. That section and the subcommand's
own built-in patterns are the only difference, so the two cannot drift apart.

`wado query references` walks the same way but names no section: a fixture
`[test]` or `[format]` excludes is still a place a symbol is used. `.gitignore`,
submodules and dot-prefixed entries do prune it, because those hide a file from
the repository rather than from one subcommand. The queried module is imported
whatever the walk returns, so naming a file directly always resolves it.

### CLI flags

| Flag                    | Effect                                                    |
| ----------------------- | --------------------------------------------------------- |
| `--filter <pat>`        | Keep paths matching the pattern. Repeatable; OR-combined. |
| `--exclude <pat>`       | Drop paths matching the pattern. Repeatable.              |
| `-O<n>`                 | Optimization level for the compile step.                  |
| `-p <N>` / `--parallel` | Parallel test workers.                                    |
| `--dir <host[::guest]>` | Preopen a host directory for WASI filesystem access.      |
| `--no-dir`              | Disable the default `(".", ".")` preopen.                 |

## Consequences

### User-visible

- `wado test` (no arguments) walks the project root from cwd, honouring
  `.gitignore`, `.gitmodules`, dot-prefixed paths, nested `wado.toml`
  boundaries, and `[test].exclude` automatically. No flags required for the
  common case.
- `*_test.wado` is no longer required for discovery. It remains a
  recommended convention for files that are exclusively tests, as a
  human-readable signal.
- `--filter` is path-based wildcard matching; users expecting regex must
  adjust.
- A compile error in any reached `.wado` file fails `wado test`, even when
  the file has no test blocks.
- Test blocks in transitively imported modules are not executed
  per-importer; they only run in the file that owns them.

### Implementation

- `wado-cli/src/discover.rs`: walker with in-process `.gitignore` /
  `.gitmodules` parsing, dot-prefix filter, nested-`wado.toml` boundaries,
  manifest + CLI excludes, and symlink cycle detection. Glob patterns are
  matched with `require_literal_separator: true`; `dir/**` is augmented
  with the bare `dir` prefix so directory excludes behave intuitively.
- `wado-cli/src/test.rs`: turns the walker output into a `Vec<PackageRun>`
  (root + recursively discovered sub-packages), applies `--filter`, drives
  the compile/run pipeline per package, and emits the per-package and
  aggregate three-axis summaries.
- `wado-cli/src/test_selection.rs`: takes out the files an importer's compile
  answers for.
- `wado-manifest/`: `[test].exclude: Vec<String>` on the manifest schema.
- `wado-compiler/src/loader.rs`: `#include_str` / `#include_bytes` path
  resolution recognises the entry module so that running with a
  `./pkg/src/main.wado`-style argument no longer doubles the base path.
- `wado-compiler` (test runner side): only entry-module test blocks are
  registered as exports — sealed by a fixture pair under
  `tests/fixtures/test_imported_test_block_skipped.wado` that traps in an
  imported test block and asserts that `wado test` never invokes it.

### Trade-offs

- Discovery cost grows with the project size. Mitigated by parallel
  compilation and by `[test].exclude` for known-large fixture trees.
- Sub-package recursion duplicates some bookkeeping (each package gets its
  own summary line) but keeps each package's results attributable.

## Package-Local Files

Each test file's store preopens the root of its own package as `.`, unless
`--dir` or `--no-dir` is given, which then applies to every file. The package
root is the nearest directory holding a `wado.toml`, found from the file itself,
so it is the same whether the walk reached the file or a path argument named it.

One `.` for the whole invocation made a test's result depend on where
`wado test` was started. `package-loam`'s command-line tests read
`conformance/branch.onnxtext` and passed when run inside the package, then
failed under the run of every package, which starts at the repository root.
`#include_str` sidesteps that for a file known at compile time, but not for one
a test writes and reads back, such as a scratch directory under `target/`.
