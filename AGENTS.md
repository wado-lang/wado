# The Wado Programming Language

This document describes how to develop the Wado compiler toolchain.

## Principles

- Succinctly — say and write the least that fully conveys the point.
- Fix-forward — fix the cause of a defect and move forward; never backtrack.
- Fix the class — a defect is one instance; fix what admits the class.
- One question, one answer — whatever the code must decide is decided in one place, and everything else asks it. Two answers disagree on some input, and that input is a bug.
- Design is the user's call — a rule invented to soften a fix's side effect is a design decision: propose it with the trade-off.
- A settled question is not asked — what a rule here already decides is done, not put to the user.
- The long-term ideal is always an option. The options put to the user include the one that is ideal in the long run, however large the change. Every rule of the specification is provisional, so the ideal may change any of them. Recommend it in the words "The long-term ideal is X."

## In Progress: References Are Being Redesigned

Do not touch how `&`, `&mut`, `Shared` and closure capture work.
[WEP: Second-Class References](./docs/wep-2026-12-22-second-class-references.md)
replaces them, and their bugs go with them. Only work on that WEP's roadmap
changes their behaviour or their implementation. Code may use them as before.

A bug already in them is not fixed, whatever the rules below say of compiler bugs
and pre-existing issues. Where one blocks your task, tell the user and name the
WEP. A bug your own change introduces is still yours to fix.

## Development

This project uses [mise](https://mise.jdx.dev/) to manage dev tools. Project tasks are defined in `mise.toml`. Run `mise tasks` to discover available tasks.

### When Starting a Task

Run the following to set up your development environment:

```sh
mise trust                 # trust the mise.toml config (first time only)
mise run on-task-started   # install project tools
```

Once you cut the branch, attach `wado-lang/wado` to the session with
`add_repo` and `push` access. A session without it cannot subscribe to its
pull request's activity.

### The Cycle

Write the change, commit it, invoke the `/distill` skill, then test. `/distill`
is the last of the editing rather than a phase after it, so one test run at the
end answers for the change and for what `/distill` edited. A run on either side
of it is the same run spent twice.

Each commit runs the tests of what it changed:

| The change touches                  | Run                     |
| ----------------------------------- | ----------------------- |
| The compiler (`wado-compiler/src/`) | `mise run test-e2e`     |
| The stdlib (`wado-compiler/lib/`)   | `mise run test-stdlib`  |
| A package (`package-*/`)            | `wado test <package>`   |
| Any other Rust crate                | `cargo test -p <crate>` |

`wado test` skips a file that passed while nothing it read has changed, so a
rerun after a Wado edit tests only what the edit reached. A rebuilt `wado`
binary reruns everything.

The full run is `mise run test`, then `mise run test-wado`. It runs once,
before the branch goes up for review. Neither compiles Loam's model programs, so
a change to what the language accepts also runs
`mise run -C package-loam check-programs`.

`mise run test-targets` prints what CI runs for the branch's pull request; the
merge queue runs everything. Where `gates` is not among the targets,
`wado test --since origin/main` replaces the full run, with
`mise run test` before it if `rust` is. Rust code or a task that starts to read a
package is declared in `tools/test_targets.wado`.

Having invoked `/distill` on this branch earlier is not a reason to skip the
next one, and answering review findings calls for another. The scope is the
whole branch every time, and what the commits since then made stale is spread
across everything the branch touched. An extra run costs nothing, so run it the
moment you wonder whether you should.

### Common Development Tasks

```sh
mise run test            # check the spec examples, then test Rust crates
mise run test-e2e        # run the compiler's e2e fixtures
mise run test-wado       # test the Wado packages, except the stdlib and Gale
mise run test-stdlib     # test the stdlib at O2; CI runs the other levels
mise run test-gale       # test Gale at O1; CI runs O2
mise run check           # run the corpus checks that finish in seconds
mise run format          # format Rust, Markdown, and Wado files
```

## Tooling

- Make every edit with the editing tools or with a tool that edits by what the syntax or semantics resolve, such as `wado-dev-tools rust-rename` and `rust-move` (the skills of those names). Never rewrite files in bulk by text (`sed`, `awk`, `perl`, a Python script), however many sites the change has. A text match breaks code it was not aimed at and misses sites it should reach, and finding both costs more than the rewrite saved. These commands are fine for reading, searching and computing.
- Run a long job in the background, one per invocation. Run one heavy job at a time; two starve each other.
- A test job's timeout is 120 minutes.
- `test`, `test-wado`, `test-stdlib`, `test-gale` and `test-fuel` refuse to start while another of the same is running (`test-e2e` counts as `test`, and `update-baselines` as `test-fuel`), naming the holder's pid — where `flock` exists; `tools/exclusive.sh` says so on stderr and runs unlocked where it does not. Abandoning a job does not stop it, so restarting after an edit means killing that pid first.
- Redirect a job's output to a file and read the file, so what you did not anticipate is still there. Scratch files go in `scratchpad/`: it is git-ignored, so `git add -A` leaves them out, and per worktree, so concurrent sessions do not overwrite each other's. A fixed path under `/tmp` is shared by every session.
- On an internal pull request, CI's `tidy` job regenerates the generated files, applies clippy and format, and pushes `chore: tidy` onto the branch. Pull before pushing.
- A wasm-tools CLI feature a task or skill needs is a `wado-dev-tools` subcommand, built on the wasm-tools crates the workspace pins. Nothing installs the CLI.
- Never edit a generated file: change its generator or source and regenerate. A generated file carries `-diff` in `.gitattributes`, so `git diff`, `git show` and `git log -p` report it as changed without printing it, and the sources stay readable. Regenerate and commit those; do not read them. `--text` prints one where you do want it. `rg` reads them like any other file; `git grep` calls them binary.
- `git diff <base> -- $(tools/changed-sources.sh)` narrows further, to the changed paths themselves: a stat line or a rename for a generated or vendored file is gone too.
- To find a Rust or Wado declaration by its signature or by what it does, rather than by a name you already know, `package-firebrand` can search for it; [its README](./package-firebrand/README.md) says how.

## General Rules

- Read the `documentation` skill before writing or editing any doc, comment, `AGENTS.md`, skill or `.md` file.
- Write in English.
- Commit and push each self-contained unit without asking, never onto `main`.
- Read the whole diff before committing.
- A defect found mid-task is fixed on the branch in hand, never on a side branch or worktree.
- Delete the local branches `git branch --merged main` lists without asking, except `main` and a branch with no commits of its own yet. Never one `--no-merged` lists.
- A compiler rule that blocks an edit is a suspect, not an obstacle to route around.
- An input nobody would supply is bounded by one constant where it enters, not modelled through the code.
- Perform red/green TDD.
- A compiler bug is always P0 — no exceptions. The instant you suspect one, stop all other work, and as the top priority write a minimal reproducible e2e fixture and fix it.
- A pre-existing issue must be fixed, with TDD when practical.
- Use plain `cargo build` / `cargo run` / `cargo test` (the `dev` profile) for iteration. `Cargo.toml` raises `opt-level` on `wado-compiler`, `wado-dev-tools`, and deps so dev-build runtime is close to release for the parts that matter. Only a binary to distribute takes `--release`, with the `dist` feature (§ The CLI), and so does a benchmark whose time is in the host rather than the guest (`http_routing`). Any other benchmark, an A/B arm included, does not: the dev profile builds wasmtime optimized too.
- Merge origin/main only through the `git-upstream-sync` skill, conflicts or not; a clean merge still ends with the tests it needs.
- A failure that shows only in CI is usually not the environment: a pull request's test jobs run on the branch merged with `main`, not on the branch head. Sync first with the `git-upstream-sync` skill and reproduce on the merged tree before suspecting anything else. `tidy` is the exception, checking out the head ref.
- Test the language from an e2e fixture. The fixtures state nearly everything the language does, diagnostics included; `wado-compiler/AGENTS.md` says how to write one.
- Write an integration test only for what no fixture can state. Put it in `tests/integration/` and declare it in that directory's `main.rs`. Each test target statically links the compiler and wasmtime for another ~150 MB, so a file in `wado-cli/tests/` becomes one, and one in `wado-compiler/tests/` is not compiled at all: that package lists its targets.
- A test of generated source checks what the text means by running it (`core:eval`), and matches the text only for what running cannot show. A text match alone passes wrong output against an equally wrong expectation.
- A regression fixture's shape is its point: when a harness cannot classify one, fix the harness, not the fixture.
- Run what the change can reach, not more: a test-only addition does not need the full suite.
- An unexplained failure indicts the measurement as often as the change: re-run the exact command by hand before believing it, and never revert a design over one. zsh does not word-split `$VAR`, so a flag list in one variable reaches a command as one argument.
- A CI-only timeout in a test that reads `wasi:clocks`, once it passes on the merged tree, is the runner's slowness, not the branch.
- A CI job cancelled because no runner acquired it means GitHub has run out of machines, not that the branch is at fault. Rerun that job until it passes, however many times it takes.
- Run `/code-review-response` to answer any review finding, whoever the reviewer is and however it reaches you. A finding arriving as a pull request event is one, and handling it straight from the event skips every step the skill ends with.
- Another implementation's code is never a source: its license does not reach this repository, and code written after reading it is a derivative. A rule comes from the specification; an implementation may be run as a black-box oracle. A package's `AGENTS.md` lists what it may read.
- Write a rule from the specification's text, read for the change, never from memory: memory carries an implementation's habits into the rule. Quote the sentence the rule follows, and transcribe a table as the specification prints it.
- Implement no deprecated cryptography. Before writing an algorithm, read its status in [NIST's transition timelines](https://csrc.nist.gov/projects/crypto-transitions/timelines), never from memory: the dates move. An exception is the user's call. Its package says that the algorithm is deprecated, until when it may be used, what needs it, and when it is removed.
- Write a script or a tool the repository keeps in Wado and run it with `wado run`. An oracle, a checker that only judges what a generator emitted, or a throwaway script may be in another language.
- A tool that edits hand-written source writes nothing by default: it prints what it would change, and `--apply` writes it. Git could undo a write, but a preview first is what a user expects of any tool. A generator that rewrites what it generates is not such a tool.
- Do not commit a binary: its diff is unreadable. Where a text form means the same, commit that instead.

## Instruction Files

The root `AGENTS.md` holds what applies everywhere. A directory's `AGENTS.md`
holds only what to keep in mind on every change there.

History, design notes, procedures and open work go elsewhere, linked from
`AGENTS.md` with a one-line summary: a package's where
[the standard package layout](./docs/spec-package-standard.md) puts them, and a
source file's overview into the file's own module doc. The
`wado-package-standard` skill holds the rules for changing a package's layout.

## The Wado Language

Much of the syntax is Rust-compatible by design, so most Rust knowledge carries
over. It stops short in a few places: a value never needs `.clone()`, `enum`,
`variant` and `flags` split what Rust puts in one `enum`, and imports follow ES
modules while tuples follow TypeScript.

@docs/cheatsheet.md is the quick reference. For the detailed specification read
`docs/spec-*.md` (one file per area, indexed in `docs/README.md`), or the WEP
that proposed a feature at `docs/wep-*.md`. `wado doc <module>` states that
module's signatures; read it rather than guess.

## The CLI

The `wado` binary is implemented in `wado-cli/`. `mise.toml` puts
`tools/bin` on `PATH`. Its `wado`, `wado-run-webgpu` and `wado-run-pjrt` each
build the dev binary before running it, so none of them runs a stale build.
`wado-run-pjrt` runs on XLA's CPU plugin unless `--plugin` names another. The
`wado-cli` skill covers every subcommand; read it before invoking `wado`.

A `wado` built without the `dist` feature, release or not, reads the stdlib and
Marl's sources from this checkout, so an edit to either needs no rebuild, and
caches what it compiles from them in its `target/<profile>/`. `--features dist`
(`-p wado-cli`) makes it self-contained: the sources embedded, the cache in the
user cache. The release workflow builds with it, and so does any binary that
outlives the checkout or must keep one version of the stdlib. A `wasm32` build
embeds the stdlib whatever its features.

The Wado formatter skips `wado-compiler/tests/**`, so an e2e fixture keeps its
hand-authored layout. Naming a file bypasses the exclusion, so never
`wado format --apply` a fixture file directly. When the syntax changes, add tests to
`wado-compiler/tests/format.rs` and the construct to
`wado-compiler/tests/format.fixtures/all_dirty.wado`.

## Repository Map

- `wado-compiler/` — the compiler: frontend, IR pipeline, optimizer, codegen. The Wado standard library (`core:*`, `wasi:*`) lives in `wado-compiler/lib/`. Internals: `docs/compiler.md`, `docs/optimizer.md`.
- `wado-cli/` — the `wado` binary.
- `wado-host/` — the native host pieces `wado-cli`, `wado-dev-tools`, the runners and the compiler's tests share.
- `wado-runtime/` — the static library `wado exe` links a program's precompiled component with: `wado-host` without its `toolchain` feature, behind a C `main`.
- `wado-dev-tools/` — the Rust tools behind `mise` tasks and skills: generators of fixtures and bundled assets, corpus checks, wasm-tools features, and the rust-analyzer driven `rust-rename` and `rust-move`.
- `wado-run-webgpu/` — the `wado run-webgpu` subcommand, a Cargo workspace of its own that no command at the repository root builds or lints. A change that reaches every crate runs `cargo clippy --all-targets` in `wado-run-webgpu/` too.
- `wado-run-pjrt/` — the `wado run-pjrt` subcommand: a wasmtime host serving the package `wado-lang:pjrt`, which it also holds, from a PJRT plugin, for Loam's XLA backend.
- `wado-lsp/` — the language service engine, also compiled to Wasm for the browser.
- `wado-playground/` — the browser playground: the compiler and `wado-lsp` in one `wasm32-unknown-unknown` module behind a small C ABI, and the page that drives it.
- `wado-vscode/` — the VS Code extension.
- `wado-from-idl/` — generates the `wasi:*` and `core:kiln` stdlib modules from WIT, and `package-web`'s DOM bindings from WebIDL.
- `wado-manifest/` — `wado.toml` / `wado.lock` parsing, validation, and dependency resolution.
- `wado-path-pattern/` — Wado's path patterns, which the manifest, the CLI's filters and a path-scoped `internal(…)` take.
- `wado-wasm-embed/` — prepares a core wasm asset for embedding in a component: memory definition to import, then a prune to the used exports.
- `wado-bundled-libm/` — deterministic math, bundled into the compiler as a Wasm module.
- `wado-bundled-icu/` — the ICU4X component behind `core:icu`, bundled into the compiler as a Wasm component; also where `core:icu` is designed and its open work tracked.
- `docs/` — the language spec (`docs/spec-*.md`), the compiler and formatter guides (`docs/compiler.md`, `docs/optimizer.md`, `docs/formatter.md`), stdlib docs, and the Wado Evolution Proposals (`docs/wep-*.md`).
- `benchmark/`, `wasm-size/` — performance and code-size measurement.
- `example/` — standalone Wado programs: CLI tools, HTTP servers and clients, SIMD and numeric demos.
- `tools/` — the scripts `mise` tasks and CI run, the baselines they check against, and `tools/bin`, the wrappers on `PATH`.
- `cloudflare-worker/` — serves a `wasi:http/service` component from a Cloudflare Worker, via jco.
- `package-crypto-ecdsa/` — ECDSA signatures over P-256 with SHA-256, with deterministic nonces. Deprecated, and kept for services that accept nothing else.
- `package-eddy/` — a code review bot in Wado, on the Anthropic API for now; later, models of several providers review a change by exchanging opinions. Its docs and research live in this repository.
- `package-firebrand/` — searches Rust and Wado declarations by name, owner, signature and doc comment, exactly or fuzzily, for a coding agent to call instead of grep.
- `package-gale/` — a parser generator compatible with ANTLR4 (`.g4`) in Wado.
- `package-gale-dart/` — a Dart parser, built with `package-gale` from the Dart SDK's spec grammar.
- `package-gale-highlight-html/` — a syntax highlighter for HTML that highlights embedded CSS and JavaScript as those languages, built with `package-gale` on the grammars-v4 grammars.
- `package-gale-highlight-wado/` — a syntax highlighter for Wado source code, built with `package-gale` from `package-wado`'s grammar.
- `package-gale-rust/` — a Rust parser, built with `package-gale` from the grammars-v4 grammar, and the repository's Rust corpus checks.
- `package-gale-typescript/` — a TypeScript parser, built with `package-gale` from the grammars-v4 grammar.
- `package-grog/` — a Protocol Buffers compiler in Wado: a `.proto` becomes Wado declarations, and the runtime library encodes them.
- `package-html/` — reads HTML into the tree a browser makes of it.
- `package-imager/` — decodes PNG, JPEG, WebP, TIFF, BMP, JPEG 2000 and Netpbm images, and encodes PNG.
- `package-jade/` — a JSON Schema 2020-12 validator in Wado.
- `package-jwt/` — JSON Web Tokens over JWS Compact, signed and verified by keys that name their own algorithm.
- `package-marl/` — a CommonMark subset in Wado.
- `package-mcp/` — a server framework for the Model Context Protocol: one variant declares the tools, served over stdio or HTTP.
- `package-re/` — linear-time regular expressions in ECMA-262's syntax.
- `package-rill/` — fine-grained reactivity: signals, and the DOM bound to them, on `package-web`.
- `package-skein/` — an MCP server that reads public Bluesky posts and profiles, over stdio, under `wado serve` or on a Cloudflare Worker.
- `package-loam/` — a tensor compiler in Wado: an ONNX graph becomes Wado source, shapes checked at build time.
- `package-wado/` — the Wado language as a package: `Wado.g4`, the grammar of Wado's whole syntax, and the parser Gale builds from it; the seed of a self-hosted compiler.
- `package-wadopoet/` — builders for generated Wado source, and the reserved vocabulary a minted name must avoid.
- `package-web/` — `wado-lang:web`: the web platform bindings, their browser glue, and `SurfaceDom`, a DOM without a browser engine that serves them under `wado test`, `wado run` and `wado serve`.
- `package-websocket/` — a WebSocket server for `ws://` on a `wasi:sockets` TCP listener.
- `package-unidiff/` — reads a unified diff, such as `git diff` prints: what each line is, the files it touches, and the lines it adds or replaces.
- `package-xml/` — reads XML 1.0 with namespaces, as a tree or as events.
- `package-cm-catalog/` — a catalog of Wasm Component Model modules for demo and testing purposes.
- `lean/` — Lean 4 models of what parts of Wado must do, and proofs about them; first `core:deflate`, judged by a decoder written from the RFCs.
- `rules/` — rules of the language as Wado functions, which the specification quotes or a WEP proposes, and what holds the compiler to them: generated e2e fixtures and tests. `wado test rules` runs them, and `docs/AGENTS.md` § Rules as Functions says how to write one.
- `vendor/` — reference specs and runtimes, as git submodules; the `vendor-submodules` skill locates and syncs them.

## Related Repositories

These live outside this repository. Attach one with `add_repo` when a task
needs it.

- [`wado-lang/wado-lang.github.io`](https://github.com/wado-lang/wado-lang.github.io) — the official site, wado-lang.org. A small CMS written in Wado turns its Markdown into the site. It also hosts the playground and examples that run Wado in a browser.
- [`wado-lang/setup-wado`](https://github.com/wado-lang/setup-wado) — a GitHub Action that installs the `wado` CLI.
- [`wado-lang/benchmark-wasm`](https://github.com/wado-lang/benchmark-wasm) — what Wasm does well and badly: one algorithm in C, Rust and Wado, natively, on wasmtime and on Node, with the released `wado`.
- [`wado-lang/windrow`](https://github.com/wado-lang/windrow) — finds similar code fragments. It is written in Wado on Gale and the parsers built with it: `package-gale-rust`, `package-gale-dart` and `package-wado`. The `distill` skill uses it.

## Wasm and WASI

Wado targets Wasm 3.0 (GC and JSPI included), the Component Model, and WASI
0.3 (p3). The Component Model's design is in
`vendor/component-model/design/mvp/`, with the Canonical ABI in
`CanonicalABI.md` and async, streams and futures in `Concurrency.md` there.
wasmtime's P3 WIT is under `vendor/wasmtime/crates/wasi/src/p3/wit/`.

Wado supports WASI at one exact version: the one wasmtime implements, which
`mise run update-stdlib-wasi` generates the stdlib from. A WASI import whose
version differs from the host's gets no workaround on Wado's side. Matching
semver-compatible versions is wasmtime's job, and Wado waits for wasmtime to
implement it.
