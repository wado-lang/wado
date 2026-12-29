# Gale — Grammar Adaptive LL Engine

Gale turns an ANTLR4 `.g4` grammar into a single, self-contained Wado parser.
You write a grammar, point a Wado `use` at it, and the compiler hands you a
parser: a lexer, a recursive-descent parser and an error-resilient parse tree.
There is no runtime to install and no version to keep in sync.

The `.g4` format is ANTLR4's; for the full grammar language, see ANTLR4's
[documentation](https://github.com/antlr/antlr4/tree/master/doc). Gale accepts
every grammar ANTLR4 accepts but one, and a few that ANTLR4 rejects where the
meaning is unambiguous. [`docs/design.md`](./docs/design.md) holds the design.

## Tutorial: a four-function calculator

We will build an interpreter for arithmetic like `2 * (3 + 4)`. The finished
code is in [`example/`](./example): `Arith.g4`, `eval.wado` (the interpreter),
`main.wado` (a CLI), and `eval_test.wado` (tests).

### 1. The grammar (a `.g4` crash course)

[`example/Arith.g4`](./example/Arith.g4):

```antlr4
grammar Arith;

prog : expr EOF ;

expr : expr ('*' | '/') expr   # MulDiv
     | expr ('+' | '-') expr   # AddSub
     | '(' expr ')'            # Paren
     | INT                     # Num
     ;

INT : [0-9]+ ;
WS  : [ \t\r\n]+ -> skip ;
```

Everything you need to read this:

- A `.g4` describes the lexer and the parser together. By convention,
  UPPERCASE rules are lexer (token) rules and lowercase rules are parser rules.
- `INT : [0-9]+ ;` is a token rule: `[...]` is a character class, and `+`/`*`/`?`
  are "one or more / zero or more / optional", as in a regex. `'...'` is a
  literal. `-> skip` throws a token away, here whitespace.
- In a parser rule, `|` separates alternatives, `( )` groups, and `EOF` matches
  the end of input.
- `# Label` names an alternative. Gale uses these labels to give you a typed
  way to tell the alternatives apart (you'll see `ExprAlt` below).
- `expr` is left-recursive (`expr ... expr`). That is allowed and idiomatic:
  alternatives listed _earlier_ bind tighter, and operators grouped in one
  alternative (`('*' | '/')`) share a precedence level and associate left. So
  `*`/`/` bind tighter than `+`/`-`, and `6 / 2 * 3` is `(6 / 2) * 3`. Gale
  rewrites the left recursion into a precedence-climbing parser for you.

### 2. Generating the parser

Point a Wado `use` at the grammar and Gale generates the parser as part of the
compile, with no separate build step. This is the opening of
[`example/eval.wado`](./example/eval.wado):

<!-- {"source": "./example/eval.wado"} -->

```wado
use arith from "./Arith.g4"
    with {
        generator: { module: "../src/generator.wado" },
    };
```

`module` names the Gale generator. A package that depends on Gale names it
`"wado-lang:gale"`.

`arith` is now an ordinary Wado module. It exports `parse` and the parse-tree
types. Because the rules are labeled, it also exports an `ExprAlt` enum with an
`expr_alt` accessor. The generated source defaults to `build/kiln/<id>/`
(gitignored, regenerated when the grammar changes); add an `output_dir`
(resolved relative to this file) to commit it to a tracked path instead.

### 3. Walking the tree: the interpreter

`arith::parse(input)` returns a `ParseResult`. A clean parse has
`result.ok() == true`; `result.cst` is the tree and `result.tokens` holds the
terminals it indexes.

The tree is a flat store read through a cursor: a `CstStore` method over a row
index (`i32`), where row 0 is the root. A node's children are walked with
`first_child` / `next_sibling`, and each is classified by `child_kind`:

```text
pub enum ChildKind { Node, Token, Missing, Skipped }

impl CstStore {
    pub fn first_child(&self, node: i32) -> i32       // -1 when none
    pub fn next_sibling(&self, child: i32) -> i32     // -1 after the last
    pub fn child_kind(&self, i: i32) -> ChildKind
    pub fn is_node(&self, i: i32) -> bool
    pub fn is_token(&self, i: i32) -> bool
    pub fn token_index(&self, i: i32) -> i32          // stream index of a terminal
    pub fn kind(&self, i: i32) -> NodeKind            // which rule built this node
    pub fn find_child(&self, i: i32, k: NodeKind) -> i32  // first child of that rule, -1 when none
    pub fn alt(&self, i: i32) -> i32                  // matched alternative, -1 when unstamped
    pub fn span(&self, i: i32) -> Span                // byte offsets into the input
    pub fn is_error(&self, i: i32) -> bool
}
```

`kind` answers with a constant of `NodeKind`, one per rule. Its name is the
rule's name as written, so `valueInfo` is `NodeKind::valueInfo` and `match` is
`NodeKind::match`. Every name Gale generates from a rule keeps the rule's
spelling the same way, as ANTLR4's do: `parse_valueInfo`, `ValueInfoAlt` and
`s.valueInfo_alt(node)`, beside `parse_value_info` and `Value_infoAlt` for a
rule `value_info`. The constants belong to the type, so a package that
re-exports `NodeKind` exports every rule's kind with it. `NodeKind` prints its
rule name through `Display`, so an unexpected node reads as its rule in a
message.

A reader that takes the whole tree in order, rather than a node at a time,
calls `walk` on the `ParseResult`. It hands over each node's kind and byte
span as it opens, each close, and each token's stream index, kind and span. A
kind comes as the grammar's own `NodeKind` or `TokenKind`. Each grammar's
types are its own, so a reader serving the parsers of several grammars takes
the kind type as a type parameter. A token that recovery inserted or skipped is
left out.

<!-- {"source": "./example/readme_test.wado"} -->

```wado
let result = arith::parse(input);
let mut depth = 0;
result.walk(&mut |event| match event {
    Open([_kind, _start, _end]) => depth += 1,
    _::Close => depth -= 1,
    Token([_index, _kind, _start, _end]) => (),
});
assert depth == 0;
```

Because `expr`'s alternatives are labeled, the parser stamps which one matched
onto each node, and exposes it as a per-rule enum plus a `CstStore` method:

```text
pub enum ExprAlt { MulDiv, AddSub, Paren, Num }
pub fn expr_alt(&self, node: i32) -> Option<ExprAlt>   // on CstStore
```

The accessor returns `Option`: a node that isn't a parsed `expr` (an
error-recovery node, say) is `None`, never a silent first alternative. So the
interpreter dispatches on the label, with no need to inspect the tree shape.
Precedence and associativity are already baked into the tree, so evaluation is
a plain fold (from [`example/eval.wado`](./example/eval.wado)):

<!-- {"source": "./example/eval.wado"} -->

```wado
fn eval_expr(s: &arith::CstStore, node: i32, toks: &arith::TokenStream) -> Result<i64, String> {
    return match s.expr_alt(node) {
        Some(_::Num) => int_value(&s, node, &toks),
        Some(_::Paren) => eval_first_child(&s, node, &toks),
        Some(_::MulDiv) => fold_binary(&s, node, &toks),
        Some(_::AddSub) => fold_binary(&s, node, &toks),
        null => panic("expr: node has no stamped alternative"),
    };
}
```

`fold_binary` walks the node's children with
`for let mut c = s.first_child(node); c >= 0; c = s.next_sibling(c)`. It
matches each on `s.child_kind(c)`: the sub-`expr` nodes are `Node`, and the
operator is a `Token`, read with `toks.token_text(s.token_index(c))`. Then it
applies the operator. `int_value` reads a `Num` node's single `INT` token. The
public entry point returns a syntax error, or a runtime error like division by
zero, as `Err` instead of trapping:

<!-- {"source": "./example/eval.wado"} -->

```wado
pub fn eval<S: AsStrSlice>(input: S) -> Result<i64, String> {
    let result = arith::parse(input);
    if !result.ok() {
        let d = result.diagnostics[0];
        return Result::Err(`${d.line}:${d.col}: ${d.message}`);
    }
    return eval_first_child(&result.cst, 0, &result.tokens);
}
```

### 4. A CLI and tests

[`example/main.wado`](./example/main.wado) is a one-screen CLI:

```sh
wado run package-gale/example/main.wado '2 * (3 + 4)'   # -> 14
wado run package-gale/example/main.wado '6 / 2 * 3'     # -> 9
```

Tests import `eval` and check results; they also exercise the generator, since
the `use ... with` above regenerates the parser at compile time:

```sh
wado test package-gale/example/eval_test.wado
```

A handy debugging aid: `to_string_tree(&result)` renders the tree as an
ANTLR4-style S-expression, e.g. `1 + 2 * 3` →
`(prog (expr (expr (expr 1)) + (expr (expr (expr 2)) * (expr (expr 3)))))`.
A test can write the tree it expects indented across lines, and compare it
through `normalize_tree` from `wado-lang:gale`, which collapses the whitespace:

<!-- {"source": "./example/readme_test.wado"} -->

```wado
assert arith::to_string_tree(&arith::parse("1 + 2")) == normalize_tree("
    (prog (expr
        (expr 1) + (expr 2)))");
```

## Beyond LL: an ALL(\*) example

Some grammars cannot be parsed by any fixed-lookahead LL parser; they need
full-context (ALL(\*)) decisions. Gale handles them with no extra effort from
you. [`example/Between.g4`](./example/Between.g4) is a small one:

```antlr4
expr : INT                          # Num
     | expr 'and' expr              # And
     | expr 'or' expr               # Or
     | 'between' expr 'and' expr    # Between
     ;
```

The keyword `and` is used two ways: as the binary operator in `A and B`, and as
the mandatory separator inside `between LO and HI`. At `between LO ⟨and⟩ …`, the
parser must decide whether that `and` closes the `between` or continues `LO` as
a binary `and`. No fixed amount of lookahead settles it, because `LO` can be
arbitrarily large. Gale detects this and emits its runtime ATN simulator for
just this rule; the parser binds the `and` correctly with full context.

The interpreter ([`example/logic.wado`](./example/logic.wado)) is the same
shape as the calculator: dispatch on the generated `ExprAlt` enum
(`Num`/`And`/`Or`/`Between`) and fold. You never touch the simulator; it is an
implementation detail of the generated parser. Run the tests:

```sh
wado test package-gale/example/logic_test.wado
```

You can confirm a rule is ALL(\*)-class with `gale dump` (it prints
`Ambiguous(...)` for such a decision) and inspect the automaton with
`gale dump --atn`.

### Choosing a prediction mode

The static prediction decides what fixed lookahead can. Where it meets an
ambiguity, the `prediction` option chooses who decides: the runtime simulator,
which builds the tree ANTLR4 builds, or the longest-match scan tournament, which
is faster and can build a different one.

| `prediction`        | An ambiguity                     | A decision only the simulator can make |
| ------------------- | -------------------------------- | -------------------------------------- |
| `"exact"` (default) | simulator                        | simulator                              |
| `"longest"`         | tournament                       | refused: no parser is built            |
| `"verify"`          | simulator, beside the tournament | simulator                              |

`"exact"` builds the tree the ANTLR4 jar builds, on every input; where it does
not yet is a bug, listed in [`TODO.md`](./TODO.md). The name means only that; it
is not ANTLR4's `PredictionMode`, which chooses among the simulator's own
algorithms. The static path keeps a decision only where it is proven to pick
as the simulator does, and a decision moves to it only by such a
proof, never because no input was found where the two differ.

`"longest"` is a dialect: every ambiguity goes to the tournament, which takes the
longest match, and a grammar with a decision only the simulator can make is
refused.

`"verify"` builds the tree `"exact"` builds. Wherever `"exact"` asks the
simulator to settle an ambiguity, the parser also runs the pick `"longest"`
would make there, and keeps the first decision where the two differ. Every
parse entry then returns `Result<ParseResult, VerifyMismatch>`. A parse that
ends with no syntax error returns that decision as the error: its rule, number
and token, both picks, and the parse. One that ends with a syntax error does
not: on input the jar rejects, the simulator's pick is a guess at how to fail,
and a different pick is not a wrong one. The left-recursion loop's choice of
suffix, the lookahead DFA and the LR table are static shortcuts `"exact"` takes
too, and are checked against the simulator the same way. A non-greedy `??`
`*?` `+?` is not checked, nor is a decision in a left-recursive rule the
simulator decides as a whole. The pick computed beside
the simulator's is the one `"longest"` would make within `"exact"`'s parse, so
where `"longest"` reaches a decision by another path, around a left-recursive
atom say, its tree can still differ unreported. What the static path's
predicates print is taken back out of the output, but a predicate that changes
the parser's state changes it again, so under `"verify"` it can change the
parse. It is for finding where the tournament departs from ANTLR4 over real
inputs, not for use.

A mismatch found on a large input can be shrunk to a small one that still
shows it. `wado-lang:gale` exports `reduce`, which cuts the text down guided by
its syntax tree, and `ReduceTree`, the tree it reads. A parse's `walk` builds
that tree, handing over each node's rule and span and each token's index, kind
and span:

```text
use { reduce, ReduceTree } from "wado-lang:gale";
use { parse, NodeKind } from "./Arith.g4"
    with { generator: { module: "wado-lang:gale", options: { prediction: "verify" } } };

fn tree_of(text: &String) -> ReduceTree<NodeKind> {
    let p = parse(text).unwrap_err().parse;
    let mut tree = ReduceTree::<NodeKind>::new();
    p.walk(&mut |event| match event {
        Open([kind, start, end]) => tree.open(kind, start, end),
        _::Close => tree.close(),
        Token([_, _, start, end]) => tree.leaf(start, end),
    });
    return tree;
}

fn shrink(input: String) -> String {
    let target = parse(&input).unwrap_err();
    return reduce(input, tree_of, &mut |text| parse(text) matches {
        Err(m) && m.decision == target.decision && m.picker == target.picker
    });
}
```

The test passed to `reduce` must accept the input it starts from, and it is
asked once per distinct candidate. [`docs/reducer.md`](./docs/reducer.md) says
how the reducer works.

A mode that asks the simulator more emits a larger parser.

A `?` `*` `+` is ambiguous where its body and what follows it can start on one
token. One at the end of its alternative counts too, since its caller's
continuation is not known there. The decisions only the simulator can make are
the `between` shape above, `??`, a non-greedy loop's exit no lookahead locates,
and a group's choice between its empty alternative and another. A lexer rule the
lexer simulator matches is not affected by `prediction`.

```text
use { Parser } from "./Grammar.g4" with {
    generator: {
        module: "wado-lang:gale",
        options: { prediction: "longest" },
    },
};
```

## Resilient parsing

A generated parser is infallible: it never throws and never bails on a syntax
error. It always returns a tree plus a list of diagnostics. It repairs the
input locally and records every repair in the tree, so a broken file still
yields a usable, complete tree. This is what editors, linters, and
language servers need: they run on half-typed code far more often than on
valid code.

Feed the calculator a trailing operator and parse still succeeds, with the
stray `*` captured and one diagnostic:

<!-- {"source": "./example/readme_test.wado"} -->

```wado
let r = arith::parse("1 + 2 *");
assert !r.ok();
assert arith::to_string_tree(&r) == "(prog (expr (expr 1) + (expr 2)) <skip *>)";
assert r.diagnostics.len() == 1;
```

The one diagnostic is an `ExtraToken` at 1:6, `extraneous input "*"`.

Recovery is three first-class edits, each representable in the tree, so the
original tokens always round-trip:

| Edit                       | Store                             | Diagnostic code   |
| -------------------------- | --------------------------------- | ----------------- |
| delete a spurious terminal | `<skip x>` (`Skip` row)           | `ExtraToken`      |
| insert a missing terminal  | `<missing X>` (`Miss` row)        | `MissingToken`    |
| skip an unrecoverable run  | `<error>` region (`K_ERROR` node) | `UnexpectedToken` |

A token that doesn't start any alternative produces a `NoViableAlternative`
diagnostic; the parser then folds the open nodes closed and carries on.
`parse(input, max_errors)` caps how many diagnostics are collected before
recovery stops and folds the rest. `max_errors` defaults to unbounded and must
be `>= 1`; `1` is fail-fast that still returns a partial tree. The diagnostics
come back in source order, and the cap keeps the earliest.

### Parsing a fragment

`parse` begins at the grammar's start rule, so it expects a _whole_ document.
Tooling often runs on a snippet instead, such as a few statements in a REPL or
a selection sent to a highlighter, that the start rule can't derive. Those
tokens are otherwise left unstructured.

Set `fragment_entries` to the rules a fragment is a sequence of, usually a
statement rule, and a snippet builds real subtrees:

```text
use lang from "./Lang.g4"
    with {
        generator: {
            module: "../src/generator.wado",
            options: { fragment_entries: ["statement"] },
        },
    };
```

With a start rule of `file : item* EOF`, a pasted `let x = 1; f(x);` is not a
valid `file`, but it _is_ a run of `statement`s, so it parses as a sequence of
`statement` nodes instead of being dropped. List several unit rules
(`["statement", "item"]`) to try them in order. This is what lets a highlighter
color a snippet's interpolations and its keywords in context.

The fragment is still reported as incomplete: `result.ok()` is `false`, with a
diagnostic. The option only adds the structure. It acts only where recovery is
back at the start rule, so an error inside a nested rule recovers as it would
without it. Unset, it costs nothing.

## The generated parser API

Every generated parser module exports, at minimum:

| Item                                                              | What it is                                                                                                                                                                       |
| ----------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `parse(input) -> ParseResult`                                     | parse from the start rule                                                                                                                                                        |
| `parse_<rule>(input) -> ParseResult`                              | parse starting from any rule                                                                                                                                                     |
| `tokenize(input) -> TokenStream`                                  | run only the lexer                                                                                                                                                               |
| `TokenStream` + `kind_at` / `start_at` / `end_at` / `trivia_*_at` | token `i`'s trivia are `trivia_lo_at(i)..<trivia_hi_at(i)`                                                                                                                       |
| `to_string_tree(result: &ParseResult) -> String`                  | ANTLR4-style S-expression of the tree                                                                                                                                            |
| `ParseResult { cst, tokens, diagnostics }`                        | `.ok()` is true on a clean parse                                                                                                                                                 |
| `CstStore` + cursor methods                                       | the flat parse tree (see above)                                                                                                                                                  |
| `NodeKind::<rule>`                                                | node-kind constant for each rule (match on `s.kind(node)`)                                                                                                                       |
| `TokenKind::<NAME>`                                               | token-kind constant for each lexer rule, `EOF` and `ERROR`, a `LIT_<WORD>` for each parser literal, and a `type_<N>` for each `-> type(N)` and for kind 0, which ANTLR4 reserves |
| `<Rule>Alt` enum + `s.<rule>_alt(node) -> Option<<Rule>Alt>`      | the matched `# Label`, for labeled rules (`None` if unstamped)                                                                                                                   |

`Diagnostic` carries `line`, `col`, `message`, a `code`, and a severity
(`is_error()`); a resilient parse reports recovery edits as `Missing` /
`Skipped` children and `<error>` region nodes so the original input round-trips.

### Walking a grammar without `# Label`s

A rule with no labels stamps no alternative, so `s.alt(node)` is `-1` and there
is no `<Rule>Alt` enum. Dispatch on the node's rule instead: `s.kind(node)`
against the `NodeKind` constants. Two shapes cover most of a reader.

```text
// Every child that a given rule built.
fn children_of_kind(s: &g::CstStore, node: i32, kind: g::NodeKind) -> List<i32> {
    let mut out: List<i32> = [];
    for let mut c = s.first_child(node); c >= 0; c = s.next_sibling(c) {
        if s.is_node(c) && s.kind(c) == kind {
            out.push(c);
        }
    }
    return out;
}

// One child a rule is known to have exactly one of.
let type_node = s.find_child(value_info, g::NodeKind::type);
```

For a rule that mixes several sub-rules, walk its children once and switch on
`s.kind(c)`. The reader then does not depend on the order the grammar lists
them in.

## The `gale` command

During development the CLI is `wado run package-gale <subcommand> …` (`gale` is
shorthand). The `use ... with { generator: ... }` above is the usual path; the
CLI is for ad-hoc generation and debugging.

```sh
# Generate a parser to stdout, or to a file with --output.
wado run package-gale gen Grammar.g4
wado run package-gale gen --output Grammar_parser.wado Grammar.g4

# Options:
#   --output <f>       write the generated parser to <f> instead of stdout
#   --trace            emit a parser that logs its recursive descent
#   --prediction <m>   exact (default), longest or verify (see "Choosing a prediction mode")
#   --log-level <lvl>  gale's own threshold: trace, debug, info, warn (default),
#                      or error. Advisory grammar diagnostics sit at info.
wado run package-gale gen --trace Grammar.g4
wado run package-gale gen --log-level info Grammar.g4

# A highlight query is named by --highlights (see "Syntax highlighting").
wado run package-gale gen --highlights Grammar.highlights.scm Grammar.g4

# Inspect the prediction decision for every parser rule.
wado run package-gale dump Grammar.g4
wado run package-gale dump --atn Grammar.g4    # the simulator's automaton
wado run package-gale dump --lexer Grammar.g4  # the lexer's per-rule emit strategy
```

Multiple `.g4` files are merged (e.g. a split lexer/parser grammar). The
`trace` option is available on the `use ... with` generator config; a
highlight query rides in as an input of `type: "tree-sitter-highlights"` (see
below).

A traced parser logs through [`core:log`](../docs/stdlib-core-log.md) at
`Trace`, under the target `gale.trace`. That is below what `core:log` admits
with no sink installed, so a trace build also exports `trace_to_stderr`, which
installs one for the duration of a call:

```text
let tree = parser::trace_to_stderr(&mut || parser::to_string_tree(&parser::parse(&src)));
```

Under `wado test` the threshold is compiled down to `warn`, so a traced parser
in a test needs `wado test -D log.level=trace` as well.

## Syntax highlighting

Gale can emit a `highlight(input) -> String` function that renders source to
HTML `<span class="…">` spans. A highlight query, a subset of tree-sitter's
`highlights.scm`, enables it when it is supplied as a generator input of
`type: "tree-sitter-highlights"`. Gale reads an input by its `type`, never its
extension, and an input of `type: "antlr4"`, or of none, is a grammar. Without
a query, Gale emits no highlighter.

```text
use hl from "./JSON.g4"
    with {
        generator: {
            module: "wado-lang:gale",
            // presence enables highlighting
            inputs: [{ path: "./JSON.highlights.scm", type: "tree-sitter-highlights" }],
        },
    };

let html = hl::highlight(&"{\"k\": 42}");
```

Alongside it Gale emits `capture_vocabulary() -> List<String>`: the distinct
capture classes this grammar can emit, sorted. Feed it to `gale-highlight`'s
`Theme::unstyled` / `Theme::unknown` to catch a class a theme drops or
misspells instead of shipping it unstyled.

A query maps tokens to capture names from the tree-sitter standard vocabulary
(`keyword`, `string`, `number`, `comment`, `constant.builtin`,
`punctuation.bracket`, `operator`, …); each capture becomes a CSS class
(`punctuation.bracket` → `class="punctuation bracket"`), which you style
yourself. Three forms:

```scheme
; default: a token kind -> capture
(STRING) @string        ; by lexer-rule name
"true" @constant.builtin ; by literal text
"{" @punctuation.bracket

; override: within a parser rule, a token -> capture (the context tier)
(functionCall (IDENTIFIER) @function)

; rule capture: every token under a rule whose alternatives are each one token
(keyword) @variable
```

An override or a rule capture beats a default. For one rule and one token, the
capture written last wins. Across rules, the capture written first wins.

Match a token by its lexer-rule name `(NAME)` when the parser references it by
name, and by literal text `"…"` when it appears inline in parser rules, as
punctuation and operators do. Unknown names are reported as build warnings
and skipped.

### Starter query

A general-purpose starting point. Adapt the token names to your grammar:

```scheme
; Comments, strings, numbers (by lexer-rule name)
(COMMENT) @comment
(LINE_COMMENT) @comment
(BLOCK_COMMENT) @comment
(STRING) @string
(STRING_LITERAL) @string
(CHAR_LITERAL) @string
(NUMBER) @number
(INT) @number
(FLOAT) @number

; Keyword tokens — list each keyword your grammar defines
(K_SELECT) @keyword
(K_FROM) @keyword

; Boolean / null constants (usually inline literals)
"true" @constant.builtin
"false" @constant.builtin
"null" @constant.builtin

; Brackets and delimiters (inline literals)
"(" @punctuation.bracket
")" @punctuation.bracket
"[" @punctuation.bracket
"]" @punctuation.bracket
"{" @punctuation.bracket
"}" @punctuation.bracket
"," @punctuation.delimiter
";" @punctuation.delimiter
"." @punctuation.delimiter

; Operators (inline literals)
"+" @operator
"-" @operator
"*" @operator
"/" @operator
"=" @operator
```

See [`tests/grammars/JSON.highlights.scm`](./tests/grammars/JSON.highlights.scm)
and [`SQLite.highlights.scm`](./tests/grammars/SQLite.highlights.scm) for
complete real examples, and
[WEP: Gale Highlight Query](../docs/wep-2026-07-12-gale-highlight-query.md) for
the design.

### What the context tier buys

The override form is the reason to highlight from a parse rather than a token
stream. [`example/`](./example) carries a three-grammar demo of it.
[`MiniHtml.g4`](./example/MiniHtml.g4) imports
[`MiniCss.g4`](./example/MiniCss.g4) and [`MiniJs.g4`](./example/MiniJs.g4), so
one `use` builds a single recognizer: one lexer with three modes, one parser,
one tree. The three highlight queries ride in beside the grammars and are
concatenated, so each language keeps its own.

One line of [`MiniJs.highlights.scm`](./example/MiniJs.highlights.scm) shows
what a token stream cannot do:

```scheme
(params (JS_IDENT) @variable.parameter)
```

`arrow` and `group` both open with `(`, so whether an identifier inside the
parentheses is a parameter is settled by the `=>` after the closing paren:

```js
let add = (a, b = (1 + 2)) => a + b;   // a, b are parameters
let one = ((a));                       // a is a variable
```

Two things stand between a highlighter and that answer. A lexer classifies the
identifier when it reads it, before the deciding token exists, and no
mode-stack state brings it closer. A regex highlighter does look ahead, and
`\(([^)]*)\)\s*=>` would settle a flat parameter list. But a default value nests
parentheses, so `[^)]*` stops at the inner `)` and misses the `=>`. Finding that
closing paren means matching brackets, which no regular expression does.

The parser matches them, and the query reads the answer off the rule stack.
`MiniCss.highlights.scm` does the same in the small, though a stateful lexer
could keep up there: one `CSS_IDENT` token becomes a selector, a property, or a
value by where the parse put it.

What you pay for it is that a context capture fires only where the enclosing
rule parsed. Half-write a declaration as `a { b: }` and `b` falls back to no
class, because nothing placed it under `declaration`. Defaults still apply and
the text is preserved, so the file stays readable while you type; only the
contextual half is lost.

That also makes a grammar bug look like this limitation. If input the language
allows loses its classes, the grammar rejected it. Check there first.

The whole page's highlighted HTML is pinned in
[`example/highlight_test.wado`](./example/highlight_test.wado):

```sh
wado test package-gale/example/highlight_test.wado
```

### Composing a grammar for an embedded language

The example is also what `import` looks like for an embedded language. It needs
no feature beyond composition itself; three conventions carry it:

- The embedded grammar's lexer rules live in a mode of its own (`mode CSS;`).
  A composite has one lexer, so without a mode `MiniHtml`'s `TEXT` would
  swallow a stylesheet whole.
- Its token names are prefixed (`CSS_IDENT`, `JS_IDENT`). A composite has one
  token space, where the first rule of a given name wins and the rest are
  dropped.
- Its parser rules name their tokens rather than spelling them (`CSS_COLON`,
  not `':'`). A parser literal aliases only to a `DEFAULT_MODE` rule, so
  spelling one mints a token the delegate's mode never produces.

The host owns the boundaries and nothing else: `MiniHtml.g4` declares
`mode CSS` itself, holding just the `</style>` that leaves it, and composition
unifies the two `mode CSS` declarations by name. So the host says where each
language begins and ends, and neither delegate names its host.

The trade is that an embedded grammar no longer works on its own, since its
rules sit in a mode nothing enters. The full contract, and what a grammar
usable both ways would need, are in [`import.md`](./docs/import.md).

## Compatibility and further reading

Gale targets the full ANTLR4 `.g4` grammar syntax, plus the small superset
described in [the design](./docs/design.md).

- [`antlr4-compatibility.md`](./docs/antlr4-compatibility.md) — the compatibility
  contract, the descriptor-based test suite, and how to run it.
- [WEP: Kiln](../docs/wep-2026-04-12-kiln.md) — the `use ... with { generator }`
  mechanism Gale plugs into.
