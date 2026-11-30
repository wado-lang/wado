# Reducing a Divergence

The reducer shrinks a case where `prediction: "verify"` reports a difference to
a small grammar and a small input that still show it. Gale's own rule is that a
fix starts from a failing test. The TypeScript and Rust divergences in
[`TODO.md`](../TODO.md) show only on whole files (token 595 of
`benchmark/typescript/input.ts`, token 426 of `wado-cli/src/registry.rs`), so
neither has a test to fix against yet.

This document is a design. Nothing in it is built.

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
parser for (`tests/grammars/ANTLRv4Parser.g4`).

Gale needs no normal form of its own. An ANTLR4 grammar is already written with
quantifiers. The generated parser's `CstStore` records each rule node's kind,
byte span and alternative number. It does not record which group a child came
from, so siblings under one parent stand in for the children of a quantified
node.

## The Oracle

Under `verify`, a generated parser records the first decision where the static
pick differs from the simulator's:
`decision D at token P: <picker> picks A, the simulator S`. It panics when a
parse that recorded one ends with no syntax error (`gen_atn_verified_fn` in
`atn_sll.wado`). A candidate is interesting when it parses with no syntax error
and records a difference with the same signature as the original.

The signature is what keeps the reduction on one bug.

- In the input phase the grammar is fixed, so the decision number and the
  picker stay comparable. A difference at another decision is another bug.
- In the grammar phase, deleting an alternative or a rule renumbers both
  decisions and alternatives. Only the rule that holds the decision and the
  picker survive an edit. The message names neither the rule nor, for a
  tournament, which candidates it weighed.

## Cost

| Run (dev `wado`, cache warm)                                 | Time per run |
| ------------------------------------------------------------ | -----------: |
| A program that prints one line                               |        28 ms |
| `package-gale-rust/tools/corpus_check.wado` on an empty file |      1000 ms |
| The same on `wado-cli/src/registry.rs` (10 KB)               |      1000 ms |

Measured with `date +%s%N` around `target/debug/wado run …` on four cores.
Loading the Rust parser's component accounts for nearly all of the time; the
parse itself is lost in the noise. HDD over a 10 KB file takes on the order of a
thousand tests. One process per test makes that about seventeen minutes, while
testing inside one process costs only the parses.

So the input phase tests inside one process. The grammar phase cannot, since
each candidate grammar is a new parser to generate and compile.

## Design

### One Engine

The engine takes a text, a function that parses a text into a `CstStore`, and
the test. Each round applies these, largest node first as Perses orders them:

1. Delete: ddmin over the children of a node, as HDD does per level.
2. Hoist: replace a node with a descendant of the same rule.
3. Tokens: ddmin over the tokens that remain, for what no subtree boundary
   covers, such as a separator between two kept items.

A candidate is spliced out of the text by byte spans. The text between two kept
tokens stays as it was. Rendering tokens back from their kinds would change
what the lexer reads, as `>>` and `> >` differ in Rust. After a candidate
succeeds, the engine parses it again for the next round. Outcomes are cached by
the candidate's text. The engine stops after a round that removes nothing,
which leaves the result 1-tree-minimal.

### The Input Phase

A small tool per grammar imports it with `prediction: "verify"` and runs the
engine in one process. A test cannot survive a trap, so it needs the recorded
difference without the panic.

### The Grammar Phase

The engine parses the grammar with Gale's ANTLRv4 parser and its `Antlr4Base`
port, which `driver_cst_antlr4_test.wado` holds today. Each candidate is written
out, generated and compiled into the input phase's tool, and run on the reduced
input as a subprocess. A candidate costs seconds, so the phases alternate:
input, then grammar, then input again. A candidate that no longer generates
fails the test like any other.

The grammar's tree gives the transformations by node kind: delete an
alternative, delete an element of an alternative, delete a rule nothing
references any more, and hoist a block into its parent.

### The Result

The reduced grammar and input go into `tests/grammars/` and a driver test, as
`AGENTS.md` asks of any new e2e grammar. The jar parses both to confirm that
the tree the simulator gives is the jar's.

## Open Decisions

- [ ] How the difference reaches a caller without a trap. One way: under
  `verify` only, the generated parser also emits a function that takes the
  recorded difference, and a global that turns the panic off. A grammar
  without `verify` stays byte-identical, and the drivers keep the panic.
- [ ] Whether the message names the rule that holds the decision, so the
  grammar phase's signature needs no `gale dump` to map a decision number
  to its rule.
- [ ] Where the engine lives: a module under `src/` that the per-grammar tools
  import, or `tools/` alone.
- [ ] Whether a difference from the jar's tree, as `mise run oracle-gale`
  reports it, becomes a second test. It would reach the recovery and lexer
  divergences, at a JVM start per candidate.
