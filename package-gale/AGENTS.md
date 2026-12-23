# Gale Development Guide

Gale is a Wado-native ANTLR4-compatible parser generator. The
`wado-package-standard` skill says where each kind of file goes. The rules
below hold for every change; the rest lives in companion docs:

- [`docs/design.md`](./docs/design.md) — the goals, and the phase layers each module belongs to.
- [`docs/antlr4-compatibility.md`](./docs/antlr4-compatibility.md) — the compatibility contract, prediction / codegen design, soundness invariants, the descriptor pipeline with its setup (the ANTLR4 submodule, a JDK), and triage.
- [`docs/action.md`](./docs/action.md) — executing actions and semantic predicates.
- [`docs/resilient-parser.md`](./docs/resilient-parser.md) — error-resilient parsing and the flat CST.
- [`docs/import.md`](./docs/import.md) — grammar composition: how `import S;` resolves and what a delegate contributes.
- [`docs/testing.md`](./docs/testing.md) — the test layers and the oracle procedures.
- [`docs/debugging.md`](./docs/debugging.md) — `gale dump`, the `trace` option, the Rust corpus check, and reducing a `verify` mismatch to a small input.
- [`docs/reducer.md`](./docs/reducer.md) — the design of the reducer behind that reduction.
- [`docs/perf.md`](./docs/perf.md) — performance notes: budget, levers, and measured perf dead-ends.
- [`docs/dead-ends.md`](./docs/dead-ends.md) — prediction, predicate and lexer approaches that failed. Read the area's section before retrying anything in it.
- [`package-gale-rust`](../package-gale-rust/AGENTS.md) — the Rust grammar, Gale's largest real-world test.
- [`package-gale-typescript`](../package-gale-typescript/AGENTS.md) — the TypeScript grammar, with both Java twins for the oracle.
- [`TODO.md`](./TODO.md) — open work.

## Compatibility

Gale accepts every well-formed grammar upstream `antlr4` accepts; a real-world
`.g4` that ANTLR4 accepts but Gale rejects is a Gale bug. The one exception is
`import Foo = Bar;` (claim (a) in [`docs/antlr4-compatibility.md`](./docs/antlr4-compatibility.md)).
The published jar is the oracle, and a test that disagrees with it is wrong. The
exception is a bug in ANTLR4 itself, which Gale does not reproduce: the test
pins the corrected answer and says why, by an upstream report or the jar
contradicting itself.

- Parse trees, tokens, and semantics must match; a rendering difference that carries no structure may diverge.
- Gale may accept a grammar ANTLR4 rejects only when Gale's language model fixes its meaning, and rejects loudly where accepting would mean guessing. Each such grammar is listed, with its meaning confirmed against the jar, under "Grammars Gale accepts and ANTLR4 rejects" in [`docs/antlr4-compatibility.md`](./docs/antlr4-compatibility.md).

## License Hygiene

- Do NOT read ANTLR4 implementation source: `vendor/antlr4/tool/**/*.{java,g}` and `vendor/antlr4/runtime/**/*.java`. `permissions.deny` and `.claude/hooks/vendor-license-guard.mts` enforce it.
- OK to read: `.g4` files anywhere under `vendor/antlr4/`; `runtime-testsuite/**/*.txt` descriptors; `vendor/antlr4/doc/*.md`, the canonical `.g4` semantics.
- OK to run: the published `antlr-4.13.2-complete.jar` as a black-box oracle.

## Codegen

- Decide by prediction, not by trial: static k-token lookahead, then the runtime ATN simulator for what depth 5 cannot settle. A backtrack is allowed only where a benchmark shows it faster than the work it replaces, with the jar's tree. See "Prediction & codegen design" in [`docs/antlr4-compatibility.md`](./docs/antlr4-compatibility.md).
- Keep generated code byte-identical for grammars that do not use a feature (actions, FOLLOW gates, ATN, `trace`): gate every emit site on the feature.
- Keep the ATN off any shape the static path is proven to lex or predict as the jar does, by a proof rather than inputs where the two agree: an ATN-class rule inlines about a thousand lines of runtime. A change to what routes to the ATN, or to a static prediction trigger, runs the shapes it newly includes and newly excludes through `mise run oracle-gale <grammar.g4> <start_rule> < input` (`--tokens` for the lexer) before it is reported.
- A new lexer strategy is a new plan node in `gir/lexer_gir.wado`, never a branch in one consumer: `settle_lexer` settles the routes and plans once into `LexerDecisions`, which the emit and `gale dump --lexer` both read.
- Every byte of `src/runtime/` lands in every generated parser, so only what that parser uses goes there, and no comment (`mise run check-gale-runtime`). A string-level test helper lives in `tests/support/`, and a type only the generator needs outside `src/runtime/`, as the `.g4` lexer's `Token` does.

## Tests

`wado test package-gale`, `wado test package-gale-rust` and
`wado test package-gale-typescript` are the whole check for Gale work. `mise run test-wado` leaves out `package-gale`, which
`mise run test-gale` runs at `-O1` and CI at `-O2`. CI's run also catches what a
compiler change miscompiles.

- Pass the package directory, never a glob: the descriptor corpus sits one directory deeper (`tests/antlr4-compat/drivers/<Category>/`), and a glob that misses it passes while the drivers it skips drift behind the generator.
- A test of anything that imports `codegen.wado` belongs in `tests/codegen_test.wado`, and one of a pass below it in `tests/lower_test.wado`. Each test file compiles the part of the generator it reaches, so the two files pay for it once each. Nothing enforces this; a slow compile in `wado test` output shows the breach.
- A `.g4` change starts from a unit test in `tests/g4/{lexer,parser}_test.wado`.
- A new e2e grammar goes in `tests/grammars/` with a parse test in `tests/g4/integration_test.wado` and a driver test importing it through the generator. It opens with a comment saying which shape it pins and why that shape is hard. A grammar taken from elsewhere also carries `// Source:` (its URL) and `// License:`.
