# Gale TODO

Open work towards full ANTLR4 compatibility and the performance budget it
implies. Its context is in:

- [`antlr4-compatibility.md`](./docs/antlr4-compatibility.md) — the
  compatibility contract, prediction / codegen design, soundness invariants,
  descriptor pipeline, and triage workflow.
- [`dead-ends.md`](./docs/dead-ends.md) — the prediction, predicate and lexer
  approaches that failed.
- [`import.md`](./docs/import.md) — grammar composition: how `import S;`
  resolves and what a delegate contributes.
- [`perf.md`](./docs/perf.md) — runtime performance: benchmark state, live
  profile, what would move the needle, and measured perf dead-ends.

## Code-health bugs

### Soundness and compatibility divergence

The highest-risk bugs: a static-prediction edge or a parse/scan asymmetry that
can mis-parse valid input. An entry says how to reproduce it.

<<<<<<< HEAD
- **The TypeScript parser's tournament and lookahead DFA disagree with the
  simulator.** On `benchmark/typescript/input.ts`, the tournament picks 3 at
  decision 230, token 595, where the simulator picks 2, so `longest` builds
  another tree than `exact` there. Decision 230 is `singleExpression`'s atom
  choice, and token 595 the `new` of `new Map<string, T>()`. As a
  `singleExpression`, the jar reads `new A(b).c` as `(new A(b)).c` and
  `longest` as `new (A((b).c))`; the jar reads `new Map<string, T>()` as
  `new (Map <string, T>) ()` and `longest` as `new (Map ((<string, T>) ()))`.
  The lookahead DFA picks 19 at token 2873 of the same decision where the
  simulator picks 0, so `exact`'s tree may differ from the jar's. The
  TypeScript driver and tools generate with `exact` rather than `verify` until
  both are closed.
- **The Rust parser's tournament disagrees with the simulator.** At a
  decision in `type_` the tournament picks 2 and the simulator 0.
  `package-gale-rust/tools/reduce.wado wado-cli/src/registry.rs` reduces the
  file to `fn on_blocking() where T: , F: FnOnce() -> ProviderError + { }`,
  where the decision is at token 14, pinned by a `#[TODO]` test in
  `package-gale-rust/tests/verify_test.wado`.
  `package-gale-rust/tools/reduce_grammar.wado` reduces the grammars to
  `tests/grammars/type_bound_plus.g4`, where the same disagreement is pinned by
  `tests/driver_cst_type_bound_plus_test.wado` on
  `fn f() where T: , F: G() -> H +`. `package-gale-rust/tests/parse_test.wado`'s
  own inputs agree. The Rust driver and tools generate with `exact` rather than
  `verify` until this is closed.
- **Recovery trees diverge from ANTLR4 where the edit is Gale's own.**
  Decision sync and rule-level resync follow ANTLR4 (`resilient-parser.md`,
  "Building: TreeBuilder + recovery"), pinned against the jar in
  `tests/driver_cst_antlr_recovery_test.wado`. These places differ:
  - The `<error>` region path skips mid-input where ANTLR4 fails the rule. On
    `tests/grammars/error_recovery.g4`, `let x = } } ;` gives
    `(item let x = (<error> <skip }> <skip }>) <missing ID> ;)`, and the jar
    gives `(single (item let x = } } ;) <EOF>)`.
    `driver_cst_error_recovery_test` pins Gale's tree.
  - A scan-gated decision does not enter a body whose scan fails. On
    `e : e '+' e | INT | '(' e ')'`, the input `1 + z z` gives `(expr (e 1))`,
    and the jar gives `(expr (e (e 1) + (e z z)))`. On
    `r : 'o' ('y' 'v')? '!'`, the input `o y !` deletes `y`, and the jar gives
    `(r o y <missing 'v'> !)`. The same shape with `*` matches the jar.
  - A non-greedy loop has no loop-back sync, and a group the op walker emits
    has no entry sync.
- **Under `longest`, a contested decision ignores a predicate only the
  simulator weighs.** Such a predicate calls a member, so no scan answers it,
  and the static pick reads the tokens alone. With
  `s : q* 'a'? EOF ; q : {this.pred(false)}? 'a' | 'b' ;`, where `pred` prints
  and returns its argument, `b a` parses as `(s (q b) q (q <skip a>))`, and the
  jar gives `(s (q b) a)`. With
  `r : ({this.pred(false)}? 'a' 'b'? 'c')? 'd' | x 'd' 'e'? ; x : 'a' 'c' ;`,
  `a c d` fails, and the jar gives `(r (x a c) d)`. `exact` hands both
  decisions to the simulator and agrees with the jar, and `verify` reports
  them. With `{false}?` in place of the call, every mode agrees with the jar.
- **A lexer alternation whose arms stop at different lengths can pick an
  arm the rest of the token cannot follow.** `A : ('q' ('y' | 'yz') | 'w') 'h' ;`
  lexes `qyzh` as four tokens, and so does `B : 'k' ('y' | 'yz')? 'h' ;` on
  `kyzh`; the jar gives one token each. A fragment whose body is such an
  alternation, or a single-alternative group or fragment ending in one, lexes
  as the jar does (`lexer_alt_suffix_shapes.g4`).
- **A lexer rule called from a rule that folds case differently takes the
  first arm of its alternation.** With
  `A : B 'z' ; B options { caseInsensitive = true; } : 'a' | 'ab' ;`, `abz`
  lexes as `B:a` and two errors, and `ab` as `B:a` and an error; the jar gives
  `A:abz` and `B:ab`. The same grammar with the option on both rules, or on
  neither, lexes as the jar does.
- **`~X` and `.` match a token whose numeric type lies past the grammar's
  vocabulary.** With `r : ~X* ; s : r A EOF ;` and `H : '#' -> type(100) ;`,
  Gale parses `# a` as `(s (r #) a)`; the jar matches no set against type 100
  and reports `extraneous input '#'`.
- **A decision with 1024 or more alternatives stops the generator.**
  grammars-v4's `sql/plsql/PlSqlParser.g4` fails in `build_atn_with` on a
  1755-alternative decision: `ATN_FAILED_ALT` (1024) marks a failed
  alternative by adding itself to the alternative's number, and the config key
  in `atn_predict.wado` packs the alternative into 12 bits
  (`CFG_KEY_ALT_SLOT`) beside the state and the guard. The jar accepts the
  grammar.
- **A grammar with more than 1022 continuation sites stops the generator
  under `longest`.** A continuation slot holds a site id in 10 bits
  (`FOLLOW_SLOT_BITS`), and `gen_follow_tables` asserts `FOLLOW_SITE_LIMIT`.
  Rust's grammar (197 rules) interns 164 sites; PL/SQL hits the decision limit
  above first, so whether it hits this one is unmeasured.
||||||| 0db0d43a
Entries state the symptom, how to reproduce it, and anything already measured — not a diagnosis or a proposed fix. A diagnosis written here reads as an instruction later, and two have been wrong: one would have broken compatibility if implemented as written, the other described a difference that did not exist.

- [ ] **The TypeScript parser's tournament and lookahead DFA disagree with the simulator.** On `benchmark/typescript/input.ts`, the tournament picks 3 at decision 230, token 595, where the simulator picks 2, so `longest` builds another tree than `exact` there. Decision 230 is `singleExpression`'s atom choice, and token 595 the `new` of `new Map<string, T>()`. As a `singleExpression`, the jar reads `new A(b).c` as `(new A(b)).c` and `longest` as `new (A((b).c))`; the jar reads `new Map<string, T>()` as `new (Map <string, T>) ()` and `longest` as `new (Map ((<string, T>) ()))`. The lookahead DFA picks 19 at token 2873 of the same decision where the simulator picks 0, so `exact`'s tree may differ from the jar's. The TypeScript driver and tools generate with `exact` rather than `verify` until both are closed.
- [ ] **The Rust parser's tournament disagrees with the simulator.** At a decision in `type_` the tournament picks 2 and the simulator 0. `package-gale-rust/tools/reduce.wado wado-cli/src/registry.rs` reduces the file to `fn on_blocking() where T: , F: FnOnce() -> ProviderError + { }`, where the decision is at token 14, pinned by a `#[TODO]` test in `package-gale-rust/tests/verify_test.wado`. `package-gale-rust/tools/reduce_grammar.wado` reduces the grammars to `tests/grammars/type_bound_plus.g4`, where the same disagreement is pinned by `tests/driver_cst_type_bound_plus_test.wado` on `fn f() where T: , F: G() -> H +`. `package-gale-rust/tests/parse_test.wado`'s own inputs agree. The Rust driver and tools generate with `exact` rather than `verify` until this is closed.
- [ ] **Recovery trees diverge from ANTLR4 where the edit is Gale's own.** Decision sync and rule-level resync follow ANTLR4 (`resilient-parser.md`, "Building: TreeBuilder + recovery"), pinned against the jar in `tests/driver_cst_antlr_recovery_test.wado`. Three places still differ:
  - The `<error>` region path skips mid-input where ANTLR4 fails the rule. On `tests/grammars/error_recovery.g4`, `let x = } } ;` gives `(item let x = (<error> <skip }> <skip }>) <missing ID> ;)`, and the jar gives `(single (item let x = } } ;) <EOF>)`. `driver_cst_error_recovery_test` pins Gale's tree.
  - A scan-gated decision does not enter a body whose scan fails. On `e : e '+' e | INT | '(' e ')'`, the input `1 + z z` gives `(expr (e 1))`, and the jar gives `(expr (e (e 1) + (e z z)))`. On `r : 'o' ('y' 'v')? '!'`, the input `o y !` deletes `y`, and the jar gives `(r o y <missing 'v'> !)`. The same shape with `*` matches the jar.
  - A non-greedy loop has no loop-back sync, and a group the op walker emits has no entry sync.
- [ ] **Under `longest`, a contested decision ignores a predicate only the simulator weighs.** Such a predicate calls a member, so no scan answers it, and the static pick reads the tokens alone. With `s : q* 'a'? EOF ; q : {this.pred(false)}? 'a' | 'b' ;`, where `pred` prints and returns its argument, `b a` parses as `(s (q b) q (q <skip a>))`, and the jar gives `(s (q b) a)`. With `r : ({this.pred(false)}? 'a' 'b'? 'c')? 'd' | x 'd' 'e'? ; x : 'a' 'c' ;`, `a c d` fails, and the jar gives `(r (x a c) d)`. `exact` hands both decisions to the simulator and agrees with the jar, and `verify` reports them. With `{false}?` in place of the call, every mode agrees with the jar.
- [ ] **A lexer alternation whose arms stop at different lengths can pick an arm the rest of the token cannot follow.** `A : ('q' ('y' | 'yz') | 'w') 'h' ;` lexes `qyzh` as four tokens, and so does `B : 'k' ('y' | 'yz')? 'h' ;` on `kyzh`; the jar gives one token each. A fragment whose body is such an alternation, or a single-alternative group or fragment ending in one, lexes as the jar does (`lexer_alt_suffix_shapes.g4`).
- [ ] **A lexer rule called from a rule that folds case differently takes the first arm of its alternation.** With `A : B 'z' ; B options { caseInsensitive = true; } : 'a' | 'ab' ;`, `abz` lexes as `B:a` and two errors, and `ab` as `B:a` and an error; the jar gives `A:abz` and `B:ab`. The same grammar with the option on both rules, or on neither, lexes as the jar does.
- [ ] **`~X` and `.` match a token whose numeric type lies past the grammar's vocabulary.** With `r : ~X* ; s : r A EOF ;` and `H : '#' -> type(100) ;`, Gale parses `# a` as `(s (r #) a)`; the jar matches no set against type 100 and reports `extraneous input '#'`.
- [ ] **A decision with 1024 or more alternatives stops the generator.** grammars-v4's `sql/plsql/PlSqlParser.g4` fails in `build_atn_with` on a 1755-alternative decision: `ATN_FAILED_ALT` (1024) marks a failed alternative by adding itself to the alternative's number, and the config key in `atn_predict.wado` packs the alternative into 12 bits (`CFG_KEY_ALT_SLOT`) beside the state and the guard. The jar accepts the grammar. The fix repacks that key.
- [ ] **A grammar with more than 1022 continuation sites stops the generator under `longest`.** A continuation slot holds a site id in 10 bits (`FOLLOW_SLOT_BITS`), and `gen_follow_tables` asserts `FOLLOW_SITE_LIMIT`. Rust's grammar (197 rules) interns 164 sites; PL/SQL hits the decision limit above first, so whether it hits this one is unmeasured.
=======
Entries state the symptom, how to reproduce it, and anything already measured — not a diagnosis or a proposed fix. A diagnosis written here reads as an instruction later, and two have been wrong: one would have broken compatibility if implemented as written, the other described a difference that did not exist.

- [ ] **The TypeScript parser's tournament and lookahead DFA disagree with the simulator.** On `package-gale-typescript/benchmark/input.ts`, the tournament picks 3 at decision 230, token 595, where the simulator picks 2, so `longest` builds another tree than `exact` there. Decision 230 is `singleExpression`'s atom choice, and token 595 the `new` of `new Map<string, T>()`. As a `singleExpression`, the jar reads `new A(b).c` as `(new A(b)).c` and `longest` as `new (A((b).c))`; the jar reads `new Map<string, T>()` as `new (Map <string, T>) ()` and `longest` as `new (Map ((<string, T>) ()))`. The lookahead DFA picks 19 at token 2873 of the same decision where the simulator picks 0, so `exact`'s tree may differ from the jar's. The TypeScript driver and tools generate with `exact` rather than `verify` until both are closed. `mise run oracle-gale-typescript -- .claude/hooks/skill-invocation.mts` diverges too: the jar reads `exec(s)?.[1]` as a `singleExpression` where Gale reads an `expressionSequence`.
- [ ] **The Rust parser's tournament disagrees with the simulator.** At a decision in `type_` the tournament picks 2 and the simulator 0. `package-gale-rust/tools/reduce.wado wado-cli/src/registry.rs` reduces the file to `fn on_blocking() where T: , F: FnOnce() -> ProviderError + { }`, where the decision is at token 14, pinned by a `#[TODO]` test in `package-gale-rust/tests/verify_test.wado`. `package-gale-rust/tools/reduce_grammar.wado` reduces the grammars to `tests/grammars/type_bound_plus.g4`, where the same disagreement is pinned by `tests/driver_cst_type_bound_plus_test.wado` on `fn f() where T: , F: G() -> H +`. `package-gale-rust/tests/parse_test.wado`'s own inputs agree. The Rust driver and tools generate with `exact` rather than `verify` until this is closed.
- [ ] **Recovery trees diverge from ANTLR4 where the edit is Gale's own.** Decision sync and rule-level resync follow ANTLR4 (`resilient-parser.md`, "Building: TreeBuilder + recovery"), pinned against the jar in `tests/driver_cst_antlr_recovery_test.wado`. Three places still differ:
  - The `<error>` region path skips mid-input where ANTLR4 fails the rule. On `tests/grammars/error_recovery.g4`, `let x = } } ;` gives `(item let x = (<error> <skip }> <skip }>) <missing ID> ;)`, and the jar gives `(single (item let x = } } ;) <EOF>)`. `driver_cst_error_recovery_test` pins Gale's tree.
  - A scan-gated decision does not enter a body whose scan fails. On `e : e '+' e | INT | '(' e ')'`, the input `1 + z z` gives `(expr (e 1))`, and the jar gives `(expr (e (e 1) + (e z z)))`. On `r : 'o' ('y' 'v')? '!'`, the input `o y !` deletes `y`, and the jar gives `(r o y <missing 'v'> !)`. The same shape with `*` matches the jar.
  - A non-greedy loop has no loop-back sync, and a group the op walker emits has no entry sync.
- [ ] **Under `longest`, a contested decision ignores a predicate only the simulator weighs.** Such a predicate calls a member, so no scan answers it, and the static pick reads the tokens alone. With `s : q* 'a'? EOF ; q : {this.pred(false)}? 'a' | 'b' ;`, where `pred` prints and returns its argument, `b a` parses as `(s (q b) q (q <skip a>))`, and the jar gives `(s (q b) a)`. With `r : ({this.pred(false)}? 'a' 'b'? 'c')? 'd' | x 'd' 'e'? ; x : 'a' 'c' ;`, `a c d` fails, and the jar gives `(r (x a c) d)`. `exact` hands both decisions to the simulator and agrees with the jar, and `verify` reports them. With `{false}?` in place of the call, every mode agrees with the jar.
- [ ] **A lexer alternation whose arms stop at different lengths can pick an arm the rest of the token cannot follow.** `A : ('q' ('y' | 'yz') | 'w') 'h' ;` lexes `qyzh` as four tokens, and so does `B : 'k' ('y' | 'yz')? 'h' ;` on `kyzh`; the jar gives one token each. A fragment whose body is such an alternation, or a single-alternative group or fragment ending in one, lexes as the jar does (`lexer_alt_suffix_shapes.g4`).
- [ ] **A lexer rule called from a rule that folds case differently takes the first arm of its alternation.** With `A : B 'z' ; B options { caseInsensitive = true; } : 'a' | 'ab' ;`, `abz` lexes as `B:a` and two errors, and `ab` as `B:a` and an error; the jar gives `A:abz` and `B:ab`. The same grammar with the option on both rules, or on neither, lexes as the jar does.
- [ ] **`~X` and `.` match a token whose numeric type lies past the grammar's vocabulary.** With `r : ~X* ; s : r A EOF ;` and `H : '#' -> type(100) ;`, Gale parses `# a` as `(s (r #) a)`; the jar matches no set against type 100 and reports `extraneous input '#'`.
- [ ] **A decision with 1024 or more alternatives stops the generator.** grammars-v4's `sql/plsql/PlSqlParser.g4` fails in `build_atn_with` on a 1755-alternative decision: `ATN_FAILED_ALT` (1024) marks a failed alternative by adding itself to the alternative's number, and the config key in `atn_predict.wado` packs the alternative into 12 bits (`CFG_KEY_ALT_SLOT`) beside the state and the guard. The jar accepts the grammar. The fix repacks that key.
- [ ] **A grammar with more than 1022 continuation sites stops the generator under `longest`.** A continuation slot holds a site id in 10 bits (`FOLLOW_SLOT_BITS`), and `gen_follow_tables` asserts `FOLLOW_SITE_LIMIT`. Rust's grammar (197 rules) interns 164 sites; PL/SQL hits the decision limit above first, so whether it hits this one is unmeasured.
>>>>>>> origin/main

### Robustness on hostile input

- **Mid operands nested in each other take time growing as the fourth
  power of the depth.** With `lr_mid_operand.g4`, `x` followed by `n` ×
  `between y` and then `n` × `and z` takes 0.18M fuel at `n = 4`, 1.1M at 8,
  16M at 16 and 349M at 32 under `longest`. An `and` or `or` chain after one
  `between` grows linearly.
- **A generated parser exhausts the Wasm call stack on deeply nested
  input.** It traps instead of reporting a diagnostic. Grog's `Protobuf.g4`
  parser traps in `scan_message_def` / `scan_message_body` /
  `scan_message_element` on 20000 nested `message M {` … `}`, and Wado.g4's on
  600 nested templates (550 pass) with the host's 1 MiB stack
  (`MAX_WASM_STACK` in `wado-host`). The simulator does too:
  `AtnDfa::summarize` recurses through `summarized` once per invocation nested
  in the one it recognizes, so `r : A r B | Z ;` decided from
  `s : r X | r Y ;` traps on 100000 nested `A`. The compiler reports such
  nesting as a syntax error (`MAX_NESTING`).

## Stage C — action / predicate execution

Design in [`action.md`](./docs/action.md). Every lexer emit the match can take
replays its translatable actions in place, restructured repeats included. The
lexer `$`-attribute surface answers in a `language = Wado` body,
`@lexer::members` works under `language = Java`, and a same-named label
resolves against the rule its own alternative called. A body the translator
refuses is reported and dropped rather than replayed (`UnsupportedAction`,
warn-and-emit).

- **The lexer's `$line` has no `$`-form.** A reference to it is a loud
  error. The runtime's line index (`line_starts`) covers the whole input and is
  built after tokenizing, so a read while lexing would rescan from the start.
  No grammar asks for it.
- **A Wado `@members` block is Gale's own syntax, and nothing specifies
  it.** It is neither a Wado item nor Java. A field is `name: Type = init` like
  a struct field, but a method follows it as in an `impl`, and fields end at
  `;` or `,` like statements or struct fields. The only definition is what
  `wado_members.wado` scans (`parse_field`, `scan_to`, `closure_params_end`),
  and `action.md` covers the separators alone. Write the grammar down: what a
  field and a method may be, what separates them, and where an initializer
  ends. An initializer ending is found by scanning brackets, so the spec must
  say which commas belong to it (a turbofish's and a closure's parameters do).
- **A caller's scan reads a called rule's predicate that reads parser
  state as true.** A scan evaluates a called rule's predicate only when it
  reads no parser state or only fields the scan gate simulates. `action.md`
  counts every predicate without `$arg` / `$local` / `$ret` as
  context-independent, so one calling `p.la(1)` or a base method is read as
  true there. A scan has no `p`, and `scan_gate.wado` says why handing it the
  parser would read stale state.

### Not Stage C, and blocked

`PredictionMode` / `dumpDFA` describe ANTLR's simulator rather than the
grammar, so an action printing one is out of scope (`action.md`, "Runtime
context API").

- **The ATN-class lexer path refuses predicates.** Evaluating them inside
  `latn_match` needs a predicate transition in the blob and in the simulator.
  No grammar asks for it yet.
- **java2wado does not apply Java's numeric promotion.** An `i32` token
  member (`$X.int` / `.type` / `.line` / `.pos` / `.index`) mixed with a wider
  value-channel field (`returns [long v]` / `[float]` / `[double]`) mismatches
  Wado's strict widths, since Wado has no implicit widening. It is a loud
  compile error, not silent, and no corpus grammar hits it, so it has the
  lowest priority here.

## Descriptor corpus — coverage and re-triage

The Stage B′ JVM oracle (design in
[`antlr4-compatibility.md`](./docs/antlr4-compatibility.md)) passes every tree
it pins, and `[stage_b_oracle_todo]` is empty. Extracting needs Java and the
`vendor/antlr4` submodule, so CI does not extract. A re-extract proves an entry
is still blocked rather than merely old; the last full one ran on 2026-09-01.

`[stage_b_oracle_skip]` holds only the descriptors whose oracle output is not a
valid pin: TestRig encodes non-ASCII as `?` where Gale renders the code point,
so pinning would worsen Gale. They stay unless upstream fixes the oracle's
output encoding.

Stage B′ is the fallback for descriptors Stage B cannot compare, not a parallel
pin: the oracle manifest is written only where the descriptor's own `[output]`
is not a tree Stage B can use. So a category with no `stage_b_oracle:` test is
not by itself a gap; every comparable descriptor may be covered by Stage B
directly. Read coverage per descriptor, not per stage.

### Claim strength — what the corpus does not compare

Every one of the 357 upstream descriptors is extracted and carries claim (a).
What varies is how much the behavioural claim asserts, measured 2026-09-05:

| descriptors | strongest claim                                                    |
| ----------- | ------------------------------------------------------------------ |
| 254         | compares an output: tree, oracle tree, action print, or token dump |
| 35          | only that the parse fails                                          |
| 37          | only that the parse succeeds                                       |
| 31          | none; the `.g4` parses and nothing more                            |

The 37 are not a gap: each carries neither `[output]` nor `[errors]`, so the
descriptor holds nothing further to compare. Of the 31, 10 are `<DumpDFA()>`
ATN traces and 3 more are StringTemplate directives, out of scope for the
reasons above. What remains is a rule the extractor applies, not a
per-descriptor accident:

<<<<<<< HEAD
- **An empty `[input]` is read as "nothing to feed the parser".** Ten
  descriptors lose their test to that one conjunct, though the empty string is
  an input. Three are Lexer descriptors whose `[output]` is a real token dump
  for the empty string (`LexerExec/EOFByItself`, `EOFSuffixInFirstRule_1`,
  `EscapeTargetStringLiteral`), five are `ParserExec` ones with a non-empty
  expected print (`AStar_1`, `AorAStar_1`, `AorBStar_1`, `LL1OptionalBlock_1`,
  `ReferenceToATN_1`), and two are `ParserErrors` ones.
- **An error descriptor's `[output]` is never compared.** 15 of the 37
  `ParserErrors` / `LexerErrors` descriptors carry one alongside `[errors]`
  (`ParserErrors/ExtraneousInput`, `LexerErrors/DFAToATNThatFailsBackToDFA`,
  …), and claim (c) asserts only that the parse fails. That output is what
  error _recovery_ produced, which is where Gale and ANTLR4 are known to
  differ: Gale emits `TokenKind::ERROR` tokens where ANTLR4 skips, and its
  trees carry the `<skip …>` markers `strip_skip_markers` normalises for
  Stage B / C. It needs a design decision before a comparison: either the
  recovery output is part of the compatibility contract, and these are 15 pins
  with some marked `[stage_a_todo]`, or it is not, and that answer belongs
  here. Do not pin it to whatever Gale prints.
- **A Lexer descriptor with both `[output]` and `[errors]` matches no
  claim.** `LexerExec/RecursiveLexerRuleRefWithWildcardPlus_2` and `..Star_2`,
  excluded by the `errors.is_empty()` conjunct in claim (d). It needs the same
  decision as above, in the lexer: their expected dumps are the token stream
  ANTLR4 produces _after_ recognition errors.
- **No claim compares diagnostics.** Six descriptors outside
  `ParserErrors` / `LexerErrors` carry `[errors]` that report ambiguity or a
  predicate result without failing the parse
  (`SemPredEvalParser/SimpleValidate`, `NoTruePredsThrowsNoViableAlt`, …).
  Claim (c) is gated away from them for good reason, since
  `assert !result.ok()` would be wrong, but that leaves the `[errors]` block
  unread. A diagnostics-comparing claim needs Gale's diagnostic text and
  positions to be part of the contract, which they are not. `[errors]` also
  carries ANTLR-simulator vocabulary (`reportAttemptingFullContext d=1`) that
  has no Gale counterpart, so the portable subset needs a decision first.
- **The `superClass` lexers have no Stage B′ key of their own.**
  `antlr4_oracle.wado --super` answers for `RustLexer` against the same base
  class `package-gale-rust/src/lib.wado` ports, so its token stream could be
  oracle-pinned the way `sqlite` and `json` pin trees. `regen_oracle.wado` pins
  `to_string_tree()` output only.
- **`ANTLRv4Lexer` has no oracle.** It needs a base class on both sides.
  The Wado `impl` exists in `src/g4/antlr4.wado`, and `Antlr4Base::emit` asks
  `core:icu` for `Character.isUpperCase` through the same classifier the `.g4`
  parser reads; the `tests/grammars/java/` twin does not exist.
  `--probe-super` does not substitute, so the grammar is pinned only by
  parse-success.
- **TypeScript has both twins but no pinned oracle trees.** A file is
  compared on demand, and no test holds the jar's trees. Both twins
  approximate `IsStrictMode` the same way, from a `'use strict'` literal alone,
  since the lexer cannot see the parser's notion of scope.
- **Three descriptors are skipped, each held by a directive that changes
  what the parser produces.** `ParseTrees/AltNum` (`contextSuperClass` +
  `<TreeNodeWithAltNumField>` render alt numbers into node names),
  `ParserExec/ParserProperty` (`<ParserPropertyMember()>` declares the member
  a semantic predicate calls), `LexerExec/PositionAdjustingLexer`
  (`<PositionAdjustingLexer()>` overrides `nextToken()`). Expanding any of them
  away would leave a test that no longer tests what the descriptor is for.
  Each needs the host-side construct modelled, or the judgement that it is
  target-language-specific and stays skipped.
- **Stage B compares its expected trees through `normalize_tree`.** That
  can mask a divergence in a token whose own text ends in a space, which is why
  Stage B′ does not normalize. No committed Stage B expected tree contains
  whitespace inside token text, so this is latent rather than live.
||||||| 0db0d43a
- [ ] **An empty `[input]` is read as "nothing to feed the parser".** Ten descriptors lose their test to that one conjunct. Three are Lexer descriptors whose `[output]` is a real token dump for the empty string (`LexerExec/EOFByItself`, `EOFSuffixInFirstRule_1`, `EscapeTargetStringLiteral`), five are `ParserExec` ones with a non-empty expected print (`AStar_1`, `AorAStar_1`, `AorBStar_1`, `LL1OptionalBlock_1`, `ReferenceToATN_1`), and two are `ParserErrors` ones. The empty string is an input; the guard belongs on `[output]` alone. Two sites: the `!parsed.input.is_empty()` conjunct in each Stage A eligibility rule, and the shared `continue` gating Stage B / B′ / C.

- [ ] **An error descriptor's `[output]` is never compared.** 15 of the 37 `ParserErrors` / `LexerErrors` descriptors carry one alongside `[errors]` (`ParserErrors/ExtraneousInput`, `LexerErrors/DFAToATNThatFailsBackToDFA`, …), and claim (c) asserts only that the parse fails. That output is what error _recovery_ produced, which is where Gale and ANTLR4 are known to differ: Gale emits `TokenKind::ERROR` tokens where ANTLR4 skips, and its trees carry the `<skip …>` markers `strip_skip_markers` already normalises for Stage B / C. **Design judgement:** decide what the comparison means before writing it. Either the recovery output is part of the compatibility contract, and these are 15 pins with some marked `[stage_a_todo]`, or it is not, and that answer belongs here. Do not pin it to whatever Gale currently prints.

- [ ] **A Lexer descriptor with both `[output]` and `[errors]` matches no claim.** `LexerExec/RecursiveLexerRuleRefWithWildcardPlus_2` and `..Star_2`, excluded by the `errors.is_empty()` conjunct in claim (d). Same judgement as above, in the lexer: their expected dumps are the token stream ANTLR4 produces _after_ recognition errors.

- [ ] **No claim compares diagnostics.** Six descriptors outside `ParserErrors` / `LexerErrors` carry `[errors]` that report ambiguity or a predicate result without failing the parse (`SemPredEvalParser/SimpleValidate`, `NoTruePredsThrowsNoViableAlt`, …). Claim (c) is gated away from them for good reason, since `assert !result.ok()` would be wrong, but that leaves the `[errors]` block unread. **Design judgement:** a diagnostics-comparing claim needs Gale's diagnostic text and positions to be part of the contract, which they are not today. `[errors]` also carries ANTLR-simulator vocabulary (`reportAttemptingFullContext d=1`) that has no Gale counterpart. Decide the portable subset before adding a claim.

Remaining:

- **Pin the `superClass` lexers as their own Stage B′ key.** `antlr4_oracle.wado --super` now answers for `RustLexer` against the same base class `package-gale-rust/src/lib.wado` ports, so its token stream can be oracle-pinned the way `sqlite` and `json` pin trees. `regen_oracle.wado` pins `to_string_tree()` output only, so a token-stream key is new plumbing rather than config.
- **`ANTLRv4Lexer` has no oracle at all** until it has a base class on both sides. The Wado `impl` exists in `src/g4/antlr4.wado`, and `Antlr4Base::emit` asks `core:icu` for `Character.isUpperCase` through the same classifier the `.g4` parser reads; the `tests/grammars/java/` twin does not exist. `--probe-super` does not substitute; until then the grammar is pinned only by parse-success.
- **TypeScript has both twins but no pinned oracle trees.** A file is compared on demand, and no test holds the jar's trees. Both twins approximate `IsStrictMode` the same way, from a `'use strict'` literal alone, since the lexer cannot see the parser's notion of scope.
- **The `[skip]` bucket is down to three, each held by a directive that changes what the parser produces**: `ParseTrees/AltNum` (`contextSuperClass` + `<TreeNodeWithAltNumField>` render alt numbers into node names), `ParserExec/ParserProperty` (`<ParserPropertyMember()>` declares the member a semantic predicate calls), `LexerExec/PositionAdjustingLexer` (`<PositionAdjustingLexer()>` overrides `nextToken()`). Expanding any of them away would leave a test that no longer tests what the descriptor is for, so each needs the host-side construct genuinely modelled — or the judgement that it is target-language-specific and stays skipped.
- **Stage B compares its expected trees through `normalize_tree`.** Stage B′ no longer does — it lost a real divergence that way (a token whose own text ends in a space). Stage B is exposed to the same class of masking; no committed Stage B expected tree currently contains whitespace inside token text, so this is latent rather than live.
=======
- [ ] **An empty `[input]` is read as "nothing to feed the parser".** Ten descriptors lose their test to that one conjunct. Three are Lexer descriptors whose `[output]` is a real token dump for the empty string (`LexerExec/EOFByItself`, `EOFSuffixInFirstRule_1`, `EscapeTargetStringLiteral`), five are `ParserExec` ones with a non-empty expected print (`AStar_1`, `AorAStar_1`, `AorBStar_1`, `LL1OptionalBlock_1`, `ReferenceToATN_1`), and two are `ParserErrors` ones. The empty string is an input; the guard belongs on `[output]` alone. Two sites: the `!parsed.input.is_empty()` conjunct in each Stage A eligibility rule, and the shared `continue` gating Stage B / B′ / C.

- [ ] **An error descriptor's `[output]` is never compared.** 15 of the 37 `ParserErrors` / `LexerErrors` descriptors carry one alongside `[errors]` (`ParserErrors/ExtraneousInput`, `LexerErrors/DFAToATNThatFailsBackToDFA`, …), and claim (c) asserts only that the parse fails. That output is what error _recovery_ produced, which is where Gale and ANTLR4 are known to differ: Gale emits `TokenKind::ERROR` tokens where ANTLR4 skips, and its trees carry the `<skip …>` markers `strip_skip_markers` already normalises for Stage B / C. **Design judgement:** decide what the comparison means before writing it. Either the recovery output is part of the compatibility contract, and these are 15 pins with some marked `[stage_a_todo]`, or it is not, and that answer belongs here. Do not pin it to whatever Gale currently prints.

- [ ] **A Lexer descriptor with both `[output]` and `[errors]` matches no claim.** `LexerExec/RecursiveLexerRuleRefWithWildcardPlus_2` and `..Star_2`, excluded by the `errors.is_empty()` conjunct in claim (d). Same judgement as above, in the lexer: their expected dumps are the token stream ANTLR4 produces _after_ recognition errors.

- [ ] **No claim compares diagnostics.** Six descriptors outside `ParserErrors` / `LexerErrors` carry `[errors]` that report ambiguity or a predicate result without failing the parse (`SemPredEvalParser/SimpleValidate`, `NoTruePredsThrowsNoViableAlt`, …). Claim (c) is gated away from them for good reason, since `assert !result.ok()` would be wrong, but that leaves the `[errors]` block unread. **Design judgement:** a diagnostics-comparing claim needs Gale's diagnostic text and positions to be part of the contract, which they are not today. `[errors]` also carries ANTLR-simulator vocabulary (`reportAttemptingFullContext d=1`) that has no Gale counterpart. Decide the portable subset before adding a claim.

Remaining:

- **Pin the `superClass` lexers as their own Stage B′ key.** `antlr4_oracle.wado --super` now answers for `RustLexer` against the same base class `package-gale-rust/src/lib.wado` ports, so its token stream can be oracle-pinned the way `sqlite` and `json` pin trees. `regen_oracle.wado` pins `to_string_tree()` output only, so a token-stream key is new plumbing rather than config.
- **`ANTLRv4Lexer` has no oracle at all** until it has a base class on both sides. The Wado `impl` exists in `src/g4/antlr4.wado`, and `Antlr4Base::emit` asks `core:icu` for `Character.isUpperCase` through the same classifier the `.g4` parser reads; the Java twin does not exist. `--probe-super` does not substitute; until then the grammar is pinned only by parse-success.
- **TypeScript has both twins but no pinned oracle trees.** A file is compared on demand, and no test holds the jar's trees. Both twins approximate `IsStrictMode` the same way, from a `'use strict'` literal alone, since the lexer cannot see the parser's notion of scope.
- **The `[skip]` bucket is down to three, each held by a directive that changes what the parser produces**: `ParseTrees/AltNum` (`contextSuperClass` + `<TreeNodeWithAltNumField>` render alt numbers into node names), `ParserExec/ParserProperty` (`<ParserPropertyMember()>` declares the member a semantic predicate calls), `LexerExec/PositionAdjustingLexer` (`<PositionAdjustingLexer()>` overrides `nextToken()`). Expanding any of them away would leave a test that no longer tests what the descriptor is for, so each needs the host-side construct genuinely modelled — or the judgement that it is target-language-specific and stays skipped.
- **Stage B compares its expected trees through `normalize_tree`.** Stage B′ no longer does — it lost a real divergence that way (a token whose own text ends in a space). Stage B is exposed to the same class of masking; no committed Stage B expected tree currently contains whitespace inside token text, so this is latent rather than live.
>>>>>>> origin/main

### Composite (slave-grammar) descriptors

The composition contract is in [`import.md`](./docs/import.md). All 17
`CompositeLexers` / `CompositeParsers` descriptors are under the ordinary
eligibility rules: 15 claim (b), 2 claim (d) token dumps that pin the
composite's token numbering, and 11 Stage C output-compares, none triaged.

- **`import Foo = Bar;` is a loud error.** ANTLR4 accepts the aliased
  form, so rejecting it breaks Stage A claim (a) for a grammar upstream
  compiles, and claim (a) carves it out. The alias binds the same delegate
  `import Bar;` would. What is missing is the surface the alias exists for,
  ANTLR's `gFoo.rule` qualified references inside action bodies, and an oracle
  answer for the cases the corpus does not cover: two aliases of one grammar,
  and an alias shadowing another supplied grammar's declared name. Accepting
  the binding without the qualified references would silently drop what the
  form means.
- **An embedded delegate cannot also be used on its own.** Nesting a
  language needs the delegate's lexer rules in a mode (`example/MiniCss.g4`),
  and which mode a rule sits in is decided by the file that declares it. So a
  delegate written to be embedded starts standalone in an empty
  `DEFAULT_MODE` and lexes nothing, and one written to stand alone gets
  swallowed by the host's catch-all rule when composed. Letting the host say
  where a delegate's rules land needs `.g4` syntax ANTLR4 has no counterpart
  for, so it is a compatibility decision rather than an implementation one.
- **A composite holds one action language; a delegate cannot bring its
  own.** `options { language = X }` is read per grammar into
  `Grammar.action_language`, but a composite is one `Grammar`, so the master's
  choice governs every body, and a delegate written in another language is fed
  to the wrong translator. That fails loudly rather than silently, since
  java2wado refuses a Wado body, but it stops a Java grammar importing a Wado
  one, which is the natural way to extend a vendored grammar.
- **Stage B′ does not oracle a composite.** `antlr4_oracle.wado` invokes
  the jar on one grammar file with no slave lookup, so
  `stage_b_oracle_eligible` excludes them.

## LL prediction — parked gaps

Not queued work: these are known edges of the static path, and the complete
answer is the runtime ATN simulator (`dead-ends.md` records three over-broad
static repairs that each silently broke a real grammar). Revisit only when a
descriptor or a real grammar surfaces a regression, and pair any repair with a
rejection-case fixture.

- **Opaque first sets in the LR routing and precedence checks.**
  `op_first_has_lr` in `lower.wado` answers that any rule call may start with a
  loop operator. So a self-reference nested in a subrule and followed by a call
  (`e : e '(' (e g)? ')' | e '+' e | ID ; g : ':' ID ;`) routes the whole rule
  to the runtime simulator, which is exact but slower. The same helper decides
  the static operands' precedence floor, so reading the callee's first set
  (`GrammarAnalysis::first_of_rule`) changes parse behaviour there too, and
  needs the corpus to confirm it.

## Performance

[`perf.md`](./docs/perf.md) holds runtime performance: the benchmark state, the
live profile, the directions that would move the needle, and measured
dead-ends.

## Ideas

Untried directions for Gale's correctness and usability. None is queued work:
trying one starts by measuring whether it pays.

### Testing

<<<<<<< HEAD
- **Generate the inputs the analysis points at, where no proof reaches.** A
  static LL(k) decision is what the first checker under "Proofs" would prove.
  No proof settles whether a tournament or `longest` pick agrees with ANTLR4's
  for every input. Deciding that in general would decide whether two
  context-free languages intersect, which is undecidable. The lexer, recovery
  and predicates have no formal specification to prove against; the jar is
  their specification. For these, `gale sample <grammar> <rule>` would write
  the inputs that matter rather than random sentences: for each decision, a
  shortest sentence reaching it followed by each lookahead that separates its
  alternatives; for a tournament decision, every sequence over the tokens of
  its lookahead sets up to a length bound; and the failing inputs of the
  catalog of recovery below. Each runs under `verify`, through
  `mise run oracle-gale` against the jar, and through recovery, and a
  disagreement shrinks to a minimal grammar and input. A decision the checker
  rejects takes the same path, through the token sequence it rejects on. The
  tournament bugs above surface first on whole real files
  (`benchmark/typescript/input.ts`, the repository's `.rs` files), and
  [the reducer](./docs/reducer.md) shrinks each to a small input. Purdom's
  sentence generator (1972) covers every production; this aims at decisions
  instead.
||||||| 0db0d43a
- **Generate the inputs the analysis points at, where no proof reaches.** A static LL(k) decision is what the first checker under "Proofs" would prove. No proof settles whether a tournament or `longest` pick agrees with ANTLR4's for every input. Deciding that in general would decide whether two context-free languages intersect, which is undecidable. The lexer, recovery and predicates have no formal specification to prove against; the jar is their specification. For these, `gale sample <grammar> <rule>` would write the inputs that matter rather than random sentences: for each decision, a shortest sentence reaching it followed by each lookahead that separates its alternatives; for a tournament decision, every sequence over the tokens of its lookahead sets up to a length bound; and the failing inputs of the catalog of recovery below. Each runs under `verify`, through `mise run oracle-gale` against the jar, and through recovery, and a disagreement shrinks to a minimal grammar and input. A decision the checker rejects takes the same path, through the token sequence it rejects on. Today the tournament bugs above surface first on whole real files (`benchmark/typescript/input.ts`, the repository's `.rs` files), and [the reducer](./docs/reducer.md) shrinks each to a small input. Purdom's sentence generator (1972) covers every production; this aims at decisions instead.
=======
- **Generate the inputs the analysis points at, where no proof reaches.** A static LL(k) decision is what the first checker under "Proofs" would prove. No proof settles whether a tournament or `longest` pick agrees with ANTLR4's for every input. Deciding that in general would decide whether two context-free languages intersect, which is undecidable. The lexer, recovery and predicates have no formal specification to prove against; the jar is their specification. For these, `gale sample <grammar> <rule>` would write the inputs that matter rather than random sentences: for each decision, a shortest sentence reaching it followed by each lookahead that separates its alternatives; for a tournament decision, every sequence over the tokens of its lookahead sets up to a length bound; and the failing inputs of the catalog of recovery below. Each runs under `verify`, through `mise run oracle-gale` against the jar, and through recovery, and a disagreement shrinks to a minimal grammar and input. A decision the checker rejects takes the same path, through the token sequence it rejects on. Today the tournament bugs above surface first on whole real files (`package-gale-typescript/benchmark/input.ts`, the repository's `.rs` files), and [the reducer](./docs/reducer.md) shrinks each to a small input. Purdom's sentence generator (1972) covers every production; this aims at decisions instead.
>>>>>>> origin/main

### `gale dump`

What the dump reports on four real grammars. A decision column counts the
`Ambiguous(...)` lines giving that reason (`AmbiguityReason` in
`prediction.wado`), and a warning column the `! warning:` lines of that kind.
Each is a `grep -c` over `wado run package-gale dump <grammar>`.

| Grammar                    | opaque rule-ref | at-end vs branch | alts end together | depth limit | `optional-scan-guard-fallback` | `overlap-tournament` |
| -------------------------- | --------------: | ---------------: | ----------------: | ----------: | -----------------------------: | -------------------: |
| `TypeScriptParser.g4`      |              67 |                6 |                 2 |           0 |                             86 |                    9 |
| `SQLite.g4`                |              12 |                0 |                 0 |           0 |                             48 |                   17 |
| `css3Parser.g4`            |               8 |                1 |                 0 |           0 |                             17 |                    6 |
| `package-wado`'s `Wado.g4` |              31 |                0 |                 0 |           0 |                             78 |                   10 |

- **`--json`.** Everything the dump reports, machine-readable: the input to
  diffs, to an LSP, and to the checkers under "Proofs".
- **`--explain` for an opaque rule-ref prefix.** It accounts for nearly every
  unsettled decision in the table, and its line names no sub-rule and no
  token. Name the shared sub-rule that hides the disambiguating tokens, and
  give the token sequence past it that separates the alternatives, or say that
  none within depth 5 does. Menhir's `--explain` writes derivations of the
  same kind for an LR conflict.
- **A warnings section a reader can act on.** `diagnostic_level` (`gir.wado`)
  calls `optional-scan-guard-fallback` a shape rather than a mistake, yet it is
  most of every list above, each also repeated under its rule. Count each
  kind, and list one only where it names something the author can change. A
  first set is printed in full as well, over 60 tokens for
  `singleExpression`'s atom alternatives in TypeScript; naming the rules it
  comes from would keep a line readable.
- **Decide a rule-ref optional by its first set where it can.**
  `try_optional_scan_guard` (`lower.wado`) gives every scannable `RuleRef?` a
  speculative scan on every visit, since `optional_body_decided_by_first`
  settles token-only groups alone. Wado.g4's
  `attribute : '#' '[' identifier attrArgs? ']'` is one, though `attrArgs`
  starts with `'('` and only `']'` follows. Where the body's FIRST set is
  disjoint from what follows, one token decides on valid input. On invalid
  input, the scan skips a failing body that a one-token commit would enter and
  report, so a benchmark and the recovery trees settle whether it pays.
- **What pulled in each runtime fragment.** Name the rule and decision that
  made the generated parser inline `atn`, `follow` or `scan_memo`, since an
  ATN-class rule alone inlines about a thousand lines.
- **A catalog of recovery.** For each `expect` site, a shortest input that
  fails there and the edit Gale makes (delete, insert or an `<error>` region),
  pinned as a golden. It makes the recovery divergence above reviewable as one
  list, and it is where a grammar author would attach an error message.
  Menhir's `.messages` files are the precedent.
- **Cost warnings.** Find which grammar shapes the fourth-power mid-operand
  case and the stack exhaustion under "Robustness on hostile input" come from,
  then warn on those shapes at generation time.
- **`gale interpret`.** Parse an input from the grammar without generating and
  compiling a parser, and print the tree and each decision's pick. Menhir's
  `--interpret` is the precedent.

### Proofs

A checker that only judges what a generator emitted may be written in another
language, and Lean is the candidate. Both checkers below read
`gale dump --json` and nothing of Gale's source.

- **Check each static decision against a specification.** A Lean
  specification states ANTLR4's choice: the lowest alternative that stays
  viable in full context. The dump gives the grammar and each LL(k) decision's
  lookahead sets and the continuations they assume. The checker recomputes
  FIRST_k and FOLLOW_k from the grammar alone and accepts each decision or
  rejects it with a token sequence that breaks it, and it is proved to accept
  only decisions that agree with the specification. That makes the Codegen
  rule in [`AGENTS.md`](./AGENTS.md), a proof rather than inputs where the two
  agree, something a machine checks. Tournament and `longest` decisions are
  heuristics outside it. A sufficient condition for `longest` to agree with
  `exact` could be stated and checked the same way. Prior art: "Validating
  LR(1) parsers" (Jourdan, Pottier and Leroy, ESOP 2012), and "CoStar: A
  Verified `ALL(*)` Parser" (Lasser et al., PLDI 2021). Read the papers, not
  CoStar's code: it implements `ALL(*)`, and another implementation's code is
  never a source.
- **Check the soundness invariants on each grammar.** The invariants in
  [`antlr4-compatibility.md`](./docs/antlr4-compatibility.md) become properties
  of the dumped decisions, proved once against the specification and checked
  per grammar. A scan admits whatever the parse accepts (5, 7). A rule that
  cannot derive the empty string never matches zero tokens (8). The scan cannot
  re-enter itself without consuming input once cycle gating applies (5). This
  needs the dump to carry the scan groups and their leniency.
