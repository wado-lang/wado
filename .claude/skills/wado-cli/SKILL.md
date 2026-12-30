---
name: wado-cli
description: Applies to every invocation of the `wado` binary. Read this skill every time, rather than relying on memory of it.
---

# The `wado` CLI

`wado <command> --help` is the source of truth for flags and is thorough — it
states the allocator modes and their per-world defaults, the optimization
levels, every `dump` phase, and every `query` kind. Run it rather than guessing.

## Commands

```
Usage: wado <command> [options]

Commands:
  init [options]                                     Create a package in the current directory
  new <dir> [options]                                Create a directory and a package in it
  workspace <init | new | add | affected> [options]  Create or extend a workspace, or print what a change to it reaches
  update [options]                                   Resolve dependencies and write wado.lock
  fetch [options]                                    Download the project's dependencies and build-dependencies
  clean [options]                                    Evict derived cache state (git worktrees)
  build [options]                                    Build the project's worlds from wado.toml
  exe [options] [file.wado]                          Link a Wado CLI program into a native executable
  compile [options] <file.wado>                      Compile a single Wado source file
  check [options] [file.wado | dir]                  Verify a source file and its Kiln generators
  run [options] [file.wado]                          Compile and run a Wado CLI program
  serve [options] [file.wado]                        Compile and serve a Wado HTTP service
  test [options] [files or dirs...]                  Run tests in Wado source files
  tool [options] <dependency | file.wado> [-- args]  Run a dependency's CLI, or a file with dev-dependencies
  format [options] <file.wado>...                    Format a Wado source file
  edit <feature> [options] <operands>                Edit source by what it means, such as renaming a declaration
  doc [options] <file.wado | module>...              Generate or search the API reference of modules
  spec [options] [<name>[#section]]                  Read or search the bundled language specification
  dump [options] <file.wado>...                      Dump compiler internal state
  lean [options] <file.wado> <function>...           Translate functions into Lean definitions
  wit [options] [file.wado | dir]                    Emit the WIT contract for a Wado program
  syntax [options]                                   Generate syntax definition files
  lsp [options]                                      Start the language server (LSP over stdio)
  query <kind> [options] <file.wado>                 Query language service information
  publish [options]                                  Check whether the package can be published
  help [command]                                     Show a command's help, builtin or external

Global options:
  --help     Show this help message
  --list     List every command, builtin and external
  --version  Show version information
```

`build` works from a `wado.toml` and writes `build/<world>.wasm`. `compile`
takes exactly one source file; `dump`, `doc`, and `format` take several.
`check`, `exe`, `run`, `serve`, and `wit` fall back to the manifest when given
no path. `exe` links what `run` would run into a native executable, with the
runtime library a release `wado` carries, or the one `WADO_RUNTIME_DIR` names;
`tools/test-exe.sh` builds one.

## Reference Lookup

`wado spec` prints the specification and the cheatsheet bundled into the
binary, so they match the compiler in use. `wado doc` prints a module's API.
Each takes `--search <query>`. A hit starts with the argument that prints it: a
section for `spec`, the module whose page holds the item for `doc`.

```sh
wado spec                          # the documents
wado spec control-flow#let-else    # one section, by its GitHub anchor
wado spec --search "let else"      # sections holding every term
wado doc --search unwrap_or        # API items of every stdlib module
wado doc --search parse ./lib.wado # API items of the named inputs only
```

## External Commands

A name the list above does not hold is looked up as `wado-<name>` on `PATH`, so
`wado run-webgpu app.wado` runs `wado-run-webgpu app.wado`. The child
receives the rest of the command line unparsed and owns the exit status, and
`$WADO` names the `wado` that invoked it. `wado --list` names every one it finds.

Only `PATH` is searched, and never an entry that is empty or relative. A builtin
always wins, so a `wado-run` on `PATH` is never run; `--list` marks it.

The repository's `run-webgpu` and `run-pjrt` take every option `wado run` takes,
and add `--gpu-adapter` and `--plugin`. They build through
`wado build --embed-entry -o - [<file.wado>]`, which writes the component
`wado run` would have run to stdout, its entry in the `wado:entry` custom section.

## Target World

A Wado program targets a Wasm _world_: the CLI command (`wasi:cli/command`, the
default), the HTTP service (`wasi:http/service`, run via `wado serve`), or the
synthetic test world (selected with `--world test`, used by E2E tests). Several
defaults — including the allocator — depend on the target world.

`--world <name>` overrides it on `compile`, `check`, `dump`, and `wit` (`check`
defaults to the library world instead — see Check).
`--world test` exports the entry module's `test` blocks and drops everything
else. `run`, `serve`, and `test` pick their world automatically. `build --world <fq>` is a different flag: it selects which of `wado.toml`'s declared worlds to
build.

```sh
wado compile --world test file.wado  # compile against the test world
wado check --world test file.wado    # type-check against the test world
```

## Allocators

Two allocators are available via `--allocator <mode>`:

- `freelist` (default for every world but the test world): reclaims freed memory via a free list.
- `debug` (default for the test world): never reuses freed memory; poisons freed memory with `0xFF`; traps on a double free. For use-after-free detection.

```sh
wado compile --allocator freelist file.wado  # free-list allocator
wado compile --allocator debug file.wado     # debug allocator
```

`wado compile` selects the `debug` allocator automatically when targeting the
test world; E2E tests rely on this.

## Compile

```sh
wado compile -o file.wasm file.wado    # generate Wasm
wado compile -o file.wat file.wado     # generate WAT
wado compile --wat-to-stdout file.wado # output WAT to stdout
```

Optimization levels: `-O0` (none), `-O1` (development; the default of `run`,
`serve`, `test` and each `run-*`), `-O2` (production; the default elsewhere), `-O3`
(aggressive), `-Os` (`-O2` + strip symbols). Below `-O2`, a call marked `vouched` has its
contract checked, so pass `-O2` to measure what ships.

To inspect invalid Wasm when debugging codegen bugs, skip validation:

```sh
# Output raw Wasm bytes even if invalid
wado compile --no-validate --wat-to-stdout file.wado
```

`wado check` verifies Wado sources without emitting Wasm. It runs their Kiln
generators and resolves dependencies exactly as `compile` / `run` do, writing
what the generators produce and fetching what the cache lacks.

With no file it checks every world `wado.toml` declares, exactly the targets
`wado build` builds, and each generator a clause names by path. Last come the
package's other members, its tests among them, as one compile, which holds a
module whose `export(World::name)` names its world to that world. A member that
exports a function and that nothing gives a world fails the check. Naming a directory checks that directory's project the same
way, so a workspace member needs no `cd`. It runs at `O0` since it throws the
component away, so it reports everything a build would and skips the
optimization loop, which is most of a large build's time.

Naming a file checks that file alone, against the world whose `[world]` entry
names it, else the worlds its `export(World::name)` names, and otherwise the
library world, which requires no entry point. So a
library module checks as itself; `--world <name>` opts into a world's contract.

Lints skip `#![generated]` modules; `--lint-generated` reports there too, and
`--no-lint` reports none and skips the passes only lints need. Every compiling
subcommand takes them, and the last one given wins.

`build`, `check`, `compile`, `dump`, `run` and `test` keep the memory they free
instead of returning it to the OS, which spares a compile rebuilding it.
`--no-retain-memory` returns it, and `--retain-memory` has `serve` keep it too.
Every other subcommand, the long-running `lsp` included, returns it. `test`
returns it by default where memory would not hold every file compiling at once
beside the pages it keeps, at 8 GiB a file.

## Run

```sh
wado run file.wado  # run a CLI program with wasmtime
```

A program reaches only the directories granted to it: the current one, or
exactly the `--dir` grants once any is given. Paths open relative to a grant, so
an absolute path never opens — reach a file outside the tree by granting its
directory and naming it relative to that.

```sh
wado run --dir /tmp/scratch prog.wado Foo.g4  # Foo.g4 resolves inside /tmp/scratch
```

The network is not granted piecemeal. `run`, `test` and `serve` all let a guest
open TCP and UDP sockets and resolve names, as a native tool can. A guest that
performs none of `wasi:sockets`' effects imports none of them. To keep a service
off the network, confine the `wado serve` process itself.

## Tool

```sh
wado tool acme:fmt -- --check src   # a path or git dependency's wasi:cli/command entry
wado tool tools/gen.wado            # a file, run with the dev-dependencies imported
```

A key runs at the version `wado.lock` pins, from `[dependencies]` or
`[dev-dependencies]`. Dev-dependencies are imported by `test`, `tool`, `check`,
`query`, `dump`, `lean` and the language server; `run`, `build` and the other
commands that build what the package ships refuse a `use` of one.

## Test

`wado test` discovers and runs `test` blocks (compiled against the `test` world,
see Target World above).

```sh
wado test                           # discover and run every .wado test in the project
wado test file.wado                 # run tests in one file
wado test --filter '**/json*.wado'  # run tests in files matching a wildcard
wado test --profile guest file.wado # guest profile over that file's tests
wado test --coverage=lcov,json      # also report what ran, into build/coverage/
wado test --pgo                     # record the #[workload] tests into pgo/default.pgo
wado test --no-cache                # also rerun the files that passed before
wado test --explain-cache           # say on stderr why each file missed or was not stored
wado test --on wado-run-pjrt f.wado # run the tests on a runner's host, such as its device
wado test --since origin/main       # only the workspace's packages the branch's change reaches
```

`--since` follows path dependencies from the packages the branch changed since
it parted from the revision, uncommitted edits included. It does not see a
change to `wado` itself or to the stdlib, which reaches every package, so after
one run without it.
[What a Change Reaches](../../../docs/spec-testing.md#what-a-change-reaches)
states the rule, and `wado workspace affected --since <revision>` prints the
packages.

A file that passed, or that runs no test, is skipped while nothing it read has
changed: the summary names it on a `cached:` line. A file whose tests perform an
effect beyond writing to stdout or stderr and drawing insecure randomness (a
clock, secure randomness, a file) always runs.

A run also reads the package's `*.md` files. Every `wado` block of a package's
`README.md` quotes a file the run compiles, named in a
`<!-- {"source": "./path.wado"} -->` comment before it; a sketch is a `text`
block. [Markdown Examples](../../../docs/spec-testing.md#markdown-examples)
states the rule.

A run aims to stay within four fifths of the machine's memory, or its cgroup's
limit. It measures its own process alone, not a runner `--on` starts, and one
file larger than the limit still outgrows it. Memory bounds the default
`--parallel`. In a run that returns what it frees, every compile but the oldest
waits while memory is short, so a digest that stands still on a small machine is
not a hang. Under `--retain-memory` nothing waits.

`--coverage` prints a per-file summary after the run. `coverage.json` names,
for each region, the tests that ran it. `wado dump --coverage-plan file.wado`
shows the regions a file is measured by.

`--profile` takes one file, runs it serially, and leaves a test that hangs
unbounded — it samples on the epoch deadline the per-test timeout is counted in.
See the `wado-performance` skill for reading the profile it writes.

A failure or resolved `#[TODO]` prints its own one-line notice immediately,
otherwise a digest (`N/Total files · tests, failed, todo, skip · ETA`) prints
every 5s, ending in a `compile:`/`load:`/`skip:`/`test:` summary. `tail`ing the
last line or two is enough to read the current state of a long run.

## Serve

Use `wado serve` to run a Wado HTTP service (wasi:http/service world):

```sh
wado serve file.wado                        # serve on 0.0.0.0:8080 (default)
wado serve --addr 127.0.0.1:3000 file.wado  # serve on a custom address
```

## Fuel

`--report-fuel` meters the guest in wasmtime fuel, about one unit per Wasm
instruction, and reports what it spent. It counts instructions, not time, so
pure computation in one build spends the same fuel on every machine. A different
`-O` level or compiler change is a different build and spends differently. Host
calls and GC spend none, but a guest waiting on I/O can loop more or less,
depending on how the host answers.

```sh
wado run --report-fuel prog.wado    # stderr: fuel 477
wado test --report-fuel f.wado      # ok      f.wado :: name (2ms, fuel 890)
wado serve --report-fuel svc.wado   # stderr per request: fuel 1234 GET /path
```

A test's reading includes its instantiation. A serve reading leaves out the
query, which can carry credentials. A request that traps its worker is reported
with `(trapped)`. A guest task can outlive its response, and wasmtime can
neither cancel it nor say when it ends. What it spends before the next request
arrives gets a second line marked `(after response)`; what it spends later is
charged to that next request. A serve worker's requests would share one meter, so
`--report-fuel` forces `--workers 1 --max-concurrency 1`. Metering costs a few
percent on the benchmarks, but wasmtime's documentation cites up to 2-3x for
some workloads.

## Dump

Use `wado dump` to inspect compiler internal state for debugging.
See `wado dump --help` for the full help.

```sh
wado dump file.wado                  # show final WIR (default)
wado dump --nir file.wado            # show final NIR (after optimization)
wado dump --nir -O0 file.wado        # show NIR without optimization
wado dump --ast file.wado            # show parsed AST
wado dump --modules file.wado        # show loaded modules
wado dump --symbols file.wado        # show symbol table
wado dump --types file.wado          # show type table
wado dump --tir-resolved file.wado       # show TIR after type resolution
wado dump --tir-monomorphized file.wado  # show TIR after monomorphization
wado dump --nir-lowered file.wado        # show NIR right after lowering (before optimize)
wado dump --assert-plan file.wado        # show which operands each `assert` captures
wado dump -O2 --inline-decisions next file.wado  # what the inliner decided, and why, for names holding `next`
```

## Lean

`wado lean` translates the named functions of a file, and every function and
global they read, into Lean definitions over `lean/Wado/Prelude.lean`. It
compiles for the test world unless `--world` says otherwise, and translates
the `freelist` allocator unless `--allocator` says otherwise. It refuses, naming
the function, what it cannot keep sound.

`--tests` translates the file's test blocks too, all but the `#[TODO]` ones.
After each, a `#guard` checks that the block runs to its end, or traps if it is
`#[expect_trap]`. `lake env lean` on the output runs the guards.

```sh
wado lean wado-compiler/lib/core/deflate.wado crc32 -o scratchpad/Crc32.lean
wado lean --tests wado-compiler/tests/fixtures/value_copy_nested_write_through_payload.wado -o scratchpad/Fx.lean
```

## Query

`wado query` answers compiler questions about a symbol, for tooling and docs. A
symbol is addressed either by position (`--line`/`--column` in a file) or by
_symbol notation_ `MODULE#SYMBOL`:

- `MODULE` is the import specifier; quote it as in `use` — droppable for a scheme or bare name (`core:json`), required for a path or URL (`"./utils.wado"`).
- `SYMBOL` uses Wado's operators: bare `name` (free function/type/global), `Type::name` (associated const/fn), `Type.name` (method), `Type^Trait::name` (trait-impl member).

```sh
wado query hover --symbol core:json#from_string                   # signature / type
wado query hover --symbol ./hello.wado#run --base example          # local module
wado query definition --symbol core:cbor#CborDeserializer.peek_byte
wado query references --symbol core:cli#println --base example     # all uses (workspace)
wado query hover --line 5 --column 10 file.wado                   # position-based
wado query diagnostics file.wado                                  # errors/warnings
wado query inlay-hints file.wado                                  # hints, spliced into the source
```

`inlay-hints` takes a file, not a symbol, and prints every line that carries a
hint with the labels spliced in at the anchors an editor would render them at
(`let x‹: i32› = add(‹a: ›1, ‹b: ›2);`). That is how to check anchor placement
without reading positions off a list. `--json` prints
the raw hints instead, positioned in the LSP's default UTF-16 encoding.

`scip` takes a directory (default `.`) and writes a
[SCIP](https://github.com/scip-code/scip) index of every `.wado` file under it,
each analyzed as its own entry, to `--output` (default `index.scip`).
`--exclude <pattern>`, a path pattern (`docs/spec-path-patterns.md`), repeatable and relative to the working directory, leaves files out:

```sh
wado query scip --output wado.scip --exclude 'wado-compiler/tests/**' .
```

`reach` takes a directory (default `.`) and lists each `internal("./p", …)`
declaration and `#![internal(…)]` bound under it: the modules it admits, which
of them use it and which do not, and the paths that match no module. A module
it admits but that never uses it is where the reach could be narrowed. It
loads the directory's whole package, since a reach admits modules anywhere in
it. `--symbol` narrows the list to what bounds one declaration: its own
modifier, or else its module's bound. `--from <module>` narrows it to the
entries admitting that module. Both name a module by its path in the package.
A module whose analysis errors is left out and named on stderr:

```sh
wado query reach package-gale
wado query reach --from src/atn.wado package-gale
```

Common options:

- `--symbol <notation>` — locate by name instead of `--line`/`--column`.
- `--base <dir>` — anchor relative modules (default: cwd; `core:` / `wasi:` are location-independent).
- `--all` — include private members; the default is the public-API view (matches `wado doc`).
- `--json` — machine-readable output.

For a type, `hover` also lists its `impl` blocks. `references` loads every
`.wado` under `--base`, so it spans the workspace. See
`docs/wep-2026-06-14-symbol-notation.md` for the notation spec.

## Format

The `wado format` command formats Wado source code.

```sh
wado format src/               # print a unified diff of what would change
wado format --apply src/       # rewrite in place
wado format --check src/       # exit 1 if a file would change
```

In the wado repository, `mise run format` formats the whole workspace. Every
package skips `**/generated/**` and `**/build/**` plus its own `[format] exclude`; `[format] include` opts any of those back in. `wado-compiler` excludes
`tests/**`, so the e2e fixtures and the golden format fixtures keep the
hand-authored layouts that are part of the test.

A directory argument is walked from the package that encloses it, so the
patterns match as authored whichever subdirectory you name. Naming a file
bypasses the filters.

What the formatter decides — width, wrapping, comment placement — is in
`docs/formatter.md`.

## Edit

`wado edit <feature>` edits source by what it means. Without `--apply` it
prints each edit and changes no source. Either way it runs the package's Kiln
generators, which write their outputs.

```sh
wado edit rename src/a.wado:3:12 total             # a position, its column in bytes
wado edit rename ./src/a.wado#Point::x xx --apply  # a symbol notation, relative to --base
```

`rename` renames the declaration and every name that refers to it in the
`.wado` files of the package holding `--base` (default `.`), or under `--base`
outside a package. A trait or interface member renames with the same-named
member of every impl. A name a `use` gives, an alias or a namespace, is renamed
apart from the declaration it reaches. It refuses when any file there does not
analyze, when the declaration is in a `#![generated]` module, when a use lies
outside the package, and when the renamed program fails to compile or resolves a
name to another declaration.

A rename warns of each name it changes outside the source: a field's or case's
serialized name, `${…:?}` and `${…}` output, a component export, an effect a
library imports, and a `#[param]` global's `-D` name.
`--keep-wire-name` keeps a field's or case's serialized name instead, adding
`#[wire(name = "…")]` to it.

The edits reach the package's Markdown too: a `wado` block that names its
source (`<!-- {"source": "./tests/a.wado"} -->`) takes the edits on the lines it
quotes, so `wado test` still finds it verbatim. A block that names no source,
or no longer quotes the one it names, is left as it is, with a warning where it
spells the old name; so is a Markdown file the rename cannot read.

`--apply` writes nothing when a file it edits resolves outside the package
through a symlink, has changed since the rename read it, or cannot be written.
It replaces each file with a new one that keeps the permission bits but not the
owner, group or ACL. A replacement that fails puts back the files already
replaced. The `wado lsp`
rename refuses a file outside the package too, and leaves the rest to the
editor, which applies its edits.

## New Packages and Workspaces

`wado init` lays out a package in the current directory, as the standard package
layout says: `wado.toml`, `README.md`, `AGENTS.md` and `src/`, and `tests/`
with the library. `wado new <dir>` is `mkdir -p <dir>` and then `init` there,
and removes the directories it created when `init` fails. Each keeps a file of
the layout that is already there, but refuses an existing `wado.toml` unless
`--force` replaces it.

```sh
wado new geo --namespace acme         # a library: src/lib.wado and a test
wado new tool --namespace acme --cli  # the wasi:cli/command world: src/main.wado
wado new both --namespace acme --lib --cli
wado workspace new tools --namespace acme  # wado-workspace.toml and AGENTS.md
wado workspace add pkgs/geo           # a package already there joins `members`
```

The name is the directory's unless `--name` gives one. Under a workspace, the
package leaves out what `[workspace.package]` sets, and a directory `members`
does not name joins it, one entry per line. A directory git ignores stays out,
so `scratchpad/` makes a package of its own, which needs `--namespace`. A
workspace that itself sits in ignored space takes every new package, since git
reads no ignore rule inside it, and one `members` already names stays a member.

In this repository a package's directory is `package-<name>`, so pass the name:
`wado new package-foo --name foo` adds `package-foo` to the root workspace.
The `wado-package-standard` skill says what else a new package needs.

## Publish

`wado publish` builds the package and uploads it through `wkg`. Credentials
belong to `wkg`, not Wado — authenticate to the registry first (`docker login`,
or `WKG_OCI_USERNAME` / `WKG_OCI_PASSWORD`; for GHCR the password is a token with
the `write:packages` scope). `--dry-run` runs every readiness check without
uploading. It still builds every world, at `-O0`, to show each one compiles
into a component.

## Compilation Log and Timing

The compiler emits timestamped diagnostics to stderr. Use `--log-level` to
control verbosity (`debug`, `info`, `warn` — the default — `error`, `off`).

```sh
wado compile --log-level debug file.wado
```

## Optimizer Remarks

A `remark:` reports a cost the optimizer could not remove, at the exact source
span. They are info-level, so the default `warn` hides them — ask when chasing
why something is slower or larger than expected, not on every build.

```sh
wado check --log-level info file.wado              # runs at O0; fastest
wado check --world test --log-level info lib.wado  # a library with test blocks
```

Two kinds are reported, across the whole entry package — its entry point and
every local module it reaches. A dependency, `core:` and `wasi:` stay out:

- A **value-semantic copy that survived**. Wado deep-copies aggregates on
  assignment, argument passing, and return; the ones no pass removed are
  invisible in the source.

  ```
  file.wado:6:5: info: remark: a copy of `List<i32>` survives optimization
  ```

- A **compile-time parameter that still decides a branch**. `-D log.level=info`
  did not strip what it was told to. The remark names the parameter, and the
  intermediate global when the gate reads a derived one instead.

  ```
  file.wado:111:5: info: remark: compile-time parameter `log.level` is still read
  here through global `LOG_STATIC_LEVEL`, so this branch is decided at run time;
  the code it guards was not stripped
  ```

Design: `docs/wep-2026-06-03-optimizer-remarks.md`. What a remark is currently
expected to report is the "Not yet implemented" list in `docs/optimizer.md`.
