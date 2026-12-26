# Debugging Gale

Each `wado` command below is `cargo run --bin wado --`. For a grammar outside
the repository, grant its directory: `wado run --dir <dir> package-gale dump Grammar.g4`.

## `gale dump`

`gale dump` prints a static per-rule prediction report — rule shape, first sets, the prediction tree, and ATN-class `Ambiguous(...)` decisions with the reason the static path halted. It reflects what the emitter sees, not the raw IR.

```sh
wado run package-gale dump path/to/Grammar.g4
```

## `gale dump --lexer`

`gale dump --lexer` is the same for the lexer: per rule, the matcher covering its text (own `try_`, the keyword classifier and its carrier, the shared literal matcher, the earlier rules that subsume it, a fragment's `frag_` matchers or its inlining, `latn_match`), then each emit decision inside it with the reason a cheaper strategy was not available — plain vs lookahead-aware repeat, first-match vs arm scoring, first-match vs maximal munch. A rule whose actions run without a static `try_` to share its plan (an ATN-class one) also shows its `apply_<rule>_actions` replay. Per mode, the dispatch section lists the matchers `tokenize` tries for each first char, a split on the second char where one leaves matchers out, and the catch-alls tried last. A trailing summary tallies them, so "did my change flip a strategy" is a diff rather than a regenerate-and-grep loop.

```sh
wado run package-gale dump --lexer path/to/Grammar.g4
```

Which matcher covers a rule is its `lexer_rule_routes` entry, derived once per grammar, and the emit reads it rather than re-deciding: both "does this rule get its own `try_`" and "does the dispatch call it" are derived from that one answer, so a shortcut added to the route is one every emit site already knows about. Asking the shortcuts separately is what let a rule keep its actions past the keyword classifier and still lose them to the shared literal matcher.

The emit decisions below the route — plain vs lookahead-aware repeat, first-match vs arm scoring, maximal munch, suffix cutting, fragment calls — are the `LexerMatcherPlans` of `lexer_gir`: one tree per matcher that `gen_lexer` emits from and the dump renders. Neither decides for itself, so neither can reach a construct the other does not, and tail position is a property of the plan rather than a parameter each function re-derives. A new strategy is a new plan node with two consumers; adding a branch to only one does not compile.

The plan never holds a second copy of the same elements. A scored alternation only peeks what follows it, so that suffix stays a step of the enclosing sequence and `gen_lexer_alt_seq` re-emits those steps from a `from` index; planning it apart would let the peek and the commit choose differently. Only a non-greedy repeat's exit try is cut out, since it alone lowers what follows outside the sequence's tail position.

The test "every strategy the dump reports is one the emitter emitted" in `codegen_test.wado` counts the strategies the dump reports against the locals the emitter mints for them (`alts_best_`, `la_win_`, `la_end_`, `ng_saved_`), over shapes that force each one. The grammars are action-free on purpose: an action-carrying rule emits its body twice.

## The `trace` Option

The `trace` generator option logs a runtime event stream (enter / ok / FAIL per rule, per-alt scan lengths, the committed `pick`); its `alt#N` indices match `gale dump`. Strictly opt-in — off is byte-identical output.

It goes through `core:log` at `Trace` under the target `gale.trace`, so four gates stand between a decision and a line: the codegen switch, then `core:log`'s three tiers. `Trace` is below what `core:log` admits with no sink, so a trace build exports `trace_to_stderr(&mut || …)`, which installs one. Under `wado test` tier 1 is compiled down to `warn`, so add `-D log.level=trace` there as well.

```sh
gale gen --trace Grammar.g4
```

or `options: { trace: true }` in a Kiln `with { generator: ... }` block.

## The Rust Corpus Check

Repository-wide, the Rust corpus check is the one number that says whether a
prediction change helped, and `--tree-hash` checks that a change moved no tree.
[`package-gale-rust/docs/corpus-check.md`](../../package-gale-rust/docs/corpus-check.md)
says how to run it.

## Reducing a `verify` Mismatch

When a parse under `prediction: "verify"` reports a mismatch on a large input,
shrink the input before reading it. For Rust, run from the repository root:

```sh
wado run package-gale-rust/tools/reduce.wado wado-cli/src/registry.rs
```

It prints the reduced source to stdout. On stderr it prints the mismatch it
started from, then the reduced one and how many candidates it tested. A
candidate counts as interesting when it reports a mismatch at the same decision,
picked by the same static picker. The token number changes as the input
shrinks.

Pin the reduced input as a `#[TODO]` test, as
`package-gale-rust/tests/verify_test.wado` does, then fix the divergence and
drop the attribute. Another grammar needs its own tool: copy
`package-gale-rust/src/verified.wado` and `tools/reduce.wado`, and change the
Kiln clause, the base handlers and the test. [`reducer.md`](./reducer.md) holds
the design.

Then shrink the grammars on the reduced input:

```sh
wado run --dir . package-gale-rust/tools/reduce_grammar.wado reduced.rs build/reduced
```

It prints a line per candidate on stderr and writes each grammar it shrinks
into the output directory, from which a stopped run resumes. A candidate that
traps the generator ends the run, and `build/reduced/candidate/` keeps it; that
trap is a Gale bug. The rule and the picker must match, since the decision
number changes as the grammar shrinks. Pin the result in `tests/grammars/` with
a driver test, as `tests/driver_cst_type_bound_plus_test.wado` does.
