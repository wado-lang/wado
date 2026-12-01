# Reducing a Divergence

The reducer shrinks a case where `prediction: "verify"` reports a difference to
a small grammar and a small input that still show it. Gale's own rule is that a
fix starts from a failing test, and the divergences in [`TODO.md`](../TODO.md)
first show on whole files. The engine and the input phase are built, and the
Rust divergence is reduced; the Plan below says what is left.

## Prior Art

This survey is drawn from papers and tool documentation only, and from no
implementation.

| Work                                                                                 | What it contributes here                                                                                                                                                            |
| ------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| ddmin (Zeller and Hildebrandt, TSE 2002)                                             | Reduces a flat list to a 1-minimal one. Over the characters or tokens of source, most candidates are syntax errors.                                                                 |
| HDD (Misherghi and Su, ICSE 2006)                                                    | Runs ddmin over each level of the parse tree in turn, so a candidate removes whole subtrees.                                                                                        |
| Picireny (Hodován and Kiss, A-TEST 2016; AST 2017; ICSME 2017; A-TEST 2018)          | HDD driven by an ANTLR4 grammar. Quantifiers (`*`, `+`, `?`) keep the tree flat where recursion would nest it, and caching each candidate's outcome saves repeated tests.           |
| Hoisting (Vince, Hodován, Bársony and Kiss, AST 2021)                                | Replaces a node with a descendant derived from the same nonterminal. Deletion alone cannot remove a wrapper, such as an `if` around the statement that matters.                     |
| Perses (Sun, Li, Zhang, Gu and Su, ICSE 2018)                                        | Brings a grammar to a normal form of quantified rules, reduces the largest node first, deletes the children of a quantified node, and replaces a node with a compatible descendant. |
| Hypothesis's reducer (MacIver and Donaldson, ECOOP 2020); GReduce (arXiv 2402.04623) | Reduce the choices a generator made rather than its output. This fits inputs `gale sample` would write, not a file that already exists.                                             |
| C-Reduce (Regehr et al., PLDI 2012)                                                  | Names slippage: a reduction drifts from the bug it started with to another one the test also accepts.                                                                               |

No work found reduces the grammar itself. The grammar phase below treats a
`.g4` as one more input, parsed by the ANTLR4 grammar Gale already generates a
parser for (`assets/grammar/ANTLRv4Parser.g4`).

Gale needs no normal form of its own. An ANTLR4 grammar is already written with
quantifiers. The generated parser's `CstStore` records each rule node's kind,
byte span and alternative number. It does not record which group a child came
from, so siblings under one parent stand in for the children of a quantified
node.

## The Oracle

Under `verify`, a generated parser records the first decision where the static
pick differs from the simulator's. A parse that recorded one and ends with no
syntax error returns it as `Err(VerifyMismatch)`, which names the rule, the
decision, the token and both picks (`gen_verify_mismatch_type` in
`atn_sll.wado`). A candidate is interesting when its parse returns a mismatch
with the same signature as the original.

The signature is what keeps the reduction on one bug.

- In the input phase the grammar is fixed, so the decision number and the
  picker stay comparable. A difference at another decision is another bug.
- In the grammar phase, deleting an alternative or a rule renumbers both
  decisions and alternatives. Only the rule and the picker survive an edit.

## Cost

| Run (dev `wado`, cache warm)                                 | Time per run |
| ------------------------------------------------------------ | -----------: |
| A program that prints one line                               |           1× |
| `package-gale-rust/tools/corpus_check.wado` on an empty file |          35× |
| The same on `wado-cli/src/registry.rs` (10 KB)               |          35× |

Measured with `date +%s%N` around `target/debug/wado run …` on four cores.
Loading the Rust parser's component accounts for nearly all of the time; the
parse itself is lost in the noise. HDD over a 10 KB file takes on the order of a
thousand tests. One process per test pays the load each time, while testing
inside one process pays only the parses.

So the input phase tests inside one process. The grammar phase cannot, since
each candidate grammar is a new parser to generate and compile. By the same
measure, `gale gen --prediction verify` on the Rust grammars takes about 200×,
and running its output with a driver, compile included, about 650×. Most
candidates fail to generate and cost far less.

## Design

### One Engine

The engine takes a text, a function that gives the `ReduceTree` of a text, and
<<<<<<< HEAD
the test. A generated parser inlines its own `CstStore`, so under `verify` or
the `walk_spans` option it also carries `walk_spans`, which hands the caller each node's rule and span to
build the neutral `ReduceTree` from. Each round visits the rule nodes largest first,
||||||| bd071827f4c
the test. A generated parser inlines its own `CstStore`, so under `verify` it
also carries `walk_spans`, which hands the caller each node's rule and span to
build the neutral `ReduceTree` from. Each round visits the rule nodes largest first,
=======
the test. A generated parser inlines its own `CstStore`, so the caller builds
the neutral `ReduceTree` from the parse's `walk`, which hands over each node's
rule and span and each token's. Each round visits the rule nodes largest first,
>>>>>>> origin/main
as Perses orders them:

1. Hoist: replace a node with a descendant of the same rule.
2. Delete: ddmin over the node's children, as HDD does per level.

A candidate is spliced out of the text by byte spans. Rendering tokens back
from their kinds would change what the lexer reads, as `>>` and `> >` differ in
Rust. The engine parses the text again after each round. After a round that
removes nothing, ddmin squeezes the text between tokens: each run down to one
whitespace byte, and the runs at either end of the text away. The engine stops
when neither removes anything, which leaves the result 1-tree-minimal.
Outcomes are cached by the candidate's text.

On `wado-cli/src/registry.rs`, the Rust divergence reduces in 232 tests to
`fn on_blocking() where T: , F: FnOnce() -> ProviderError + { }`.

### The Input Phase

A small tool per grammar imports it with `prediction: "verify"` and runs the
engine in one process, which `wado-lang:gale` exports. Since the mismatch is a
returned value, a test is one parse. What the tool holds of its grammar is the
Kiln clause, the base handlers where the grammar has a base, and the test:
`package-gale-rust/src/verified.wado` and `tools/reduce.wado` are the model to
copy. A reduced input goes into a `#[TODO]` test until the divergence is fixed,
as `package-gale-rust/tests/verify_test.wado` holds the Rust one.

### The Grammar Phase

The engine reads a grammar's tree from the ANTLRv4 parser Gale generates with
its `Antlr4Base` port (`src/g4/antlr4.wado`). `wado-lang:gale` exports both
halves of the test: `grammar_tree` in `src/reduce_grammar.wado`, and
`generate_from_g4` in `src/generate.wado`, which generates a candidate's parser
in-process under `PredictionMode::Verify`. The tool
joins that parser with a driver of its own into one source and runs it with
`core:eval` under `wado run`. The driver holds the grammar's base ports and a
`run` that prints the rule and picker of the mismatch the reduced input meets.
A candidate that no longer generates fails the test before any compile.

A split grammar is two texts, so the tool reduces the parser grammar, then the
lexer grammar, and repeats until neither shrinks. A rule only the driver's
base calls stays, since a candidate without it does not compile beside the
base.

On the Rust divergence, the grammars reduce in 6,268 tests from 43 KB to
1.3 KB. Folding the remaining chain rules and the base's predicates by hand
gives `tests/grammars/type_bound_plus.g4`.
`package-gale-rust/tools/reduce_grammar.wado` is the model to copy.

The grammar's tree gives the transformations by node kind: delete an
alternative, delete an element of an alternative, delete a rule nothing
references any more, and hoist a block into its parent.

### The Result

The reduced grammar and input go into `tests/grammars/` and a driver test, as
`AGENTS.md` asks of any new e2e grammar.

The test is `verify` alone. A difference from the jar's tree is not one: the
simulator stands for the jar here, and a JVM start per candidate would cost
what the in-process test saves.

## Plan

- [x] `verify` returns the mismatch as a `Result` error naming its rule.
- [x] The engine, `src/reduce.wado`, with the input phase's transformations.
- [x] The input phase on the Rust divergence: `package-gale-rust/tools/reduce.wado`.
- [ ] The input phase on the TypeScript divergence.
- [x] The grammar phase on the Rust divergence: `package-gale-rust/tools/reduce_grammar.wado`.
- [ ] Alternate the input and grammar phases until neither shrinks.
