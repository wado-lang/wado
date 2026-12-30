# WEP: Specifications That Run

Status: draft. The [open questions](#open-questions) are not decided.

## Context

An agent writes code, tests and proofs cheaply. What stays scarce is a person's
time to judge whether the result is what was wanted. A specification is what
that person reads, so it has to be short, readable, and able to decide whether
an implementation is right.

Prose is readable, and decides nothing by itself. A test decides, but only for
the inputs its writer thought of. A proof assistant decides everything it is
asked, and few people can read what it was asked. Most of its cost is the
proof, while most of its value to a reader is the statement.

The same agent often writes the specification, the implementation and the
tests. A misunderstanding then reaches all three, and they agree.

### What three trials found

Each states a specification in Wado and compares an implementation with it.

| Subject                             | Form                     | Compared by                             | Found                                      |
| ----------------------------------- | ------------------------ | --------------------------------------- | ------------------------------------------ |
| Visibility, in the compiler         | a reference function     | fixtures generated for 990 cases        | an error in the specification's own inputs |
| `package-unidiff`, the whole reader | a property: a round trip | calls, on 32,172 small and 2,000 random | 4 bugs in the reader, 1 in a test          |
| `package-websocket`, a connection   | a state transition       | calls, on every input in every state    | 1 answer that depended on which limit hit  |

- Comparing a package costs little: the specification and the implementation are
  both Wado, so a test calls both. The compiler is the hard case. Its input is a
  program, and turning a case into one took ten times the lines of the rule.
- A specification need not be shorter than the implementation. Unidiff's is
  longer. It found bugs because it runs the other way: it writes a diff, which
  is easy, and the package reads one.
- The first draft of each specification had holes, and reading it did not show
  them. Breaking the implementation on purpose did.

The breaks were one-token changes to the source, such as `<` for `<=`. A break
that no test noticed is a survivor:

| Subject             | Breaks that compiled | Survived the examples | Survived the first specification | Survived the last |
| ------------------- | -------------------- | --------------------- | -------------------------------- | ----------------- |
| `package-unidiff`   | 63                   | 27                    | 11                               | 2                 |
| `package-websocket` | 86                   | 11                    | 13                               | 3                 |

Of the last five, two change nothing a real diff can show, and three are in
compression, which that specification leaves out. Looking into the others also
turned up code that did nothing. A throwaway script made the breaks by replacing
text, so no command reproduces the table.

## Decision

A behaviour whose cases combine is specified in Wado, by code that a test runs
against the implementation. Prose keeps the reasons, the refused alternatives,
and what code would state worse. It starts with the behaviours that are easy to
state this way.

Wado is the language because the reader knows it already, the implementation
can be called from it, and nothing has to be translated. A specification keeps
to plain Wado: lists, matches and pure functions.

### Pick the form that is shortest to read

| Form                 | Where it fits                                      | Example                                |
| -------------------- | -------------------------------------------------- | -------------------------------------- |
| A reference function | one answer, and a slow way to it is obvious        | visibility                             |
| A property           | the answer is hard to state, and a relation is not | reading what was written gives it back |
| A state transition   | the answer depends on what came before             | a WebSocket connection                 |
| A type or `contract` | what a caller owes, or a value always holds        | `String` is UTF-8                      |
| An outside standard  | an RFC, or a published test suite, settles it      | test262 for `package-re`               |

A state transition is one function, from a state and an input to the next state
and the answer:

```wado
pub fn step(state: &State, input: &Input) -> [State, Answer]
```

### What a specification states

- What is refused, and why, as much as what is accepted. The reason names the
  rule it follows.
- What it leaves open. Where the standard allows several answers, it either
  states the one chosen and calls it a choice, or admits each.
- What it leaves out, such as a mode it does not model.

### It is written from its source

A specification is written from the standard, or from what was decided, with
the implementation unread. One transcribed from the implementation agrees with
its mistakes. Facts about another program's output come from running that
program: Unidiff's fourth bug showed only once the model wrote what `diff`
really prints.

Where the two differ, the specification is suspected as well as the
implementation.

### The inputs are enumerated before they are drawn

The comparison starts with every small input, or every input in every state
reached. These name a failure by its shortest case, and they need no luck.
Random inputs come after, for what is only wrong at length. The inputs must
tell apart everything the specification does.

### It is judged by breaking the implementation

A specification is finished when each small break of the implementation it
covers either fails it or is explained: the break changes nothing that can be
observed, or it is in what the specification leaves out. Any other survivor is
one of two things. An input is missing, or the behaviour is not decided, and
then a person decides it.

### A person walks it

A state transition comes with a tool that takes one input at a time, and prints
the answer, the reason and the next state, and then what every other input would
do. A comparison cannot find a wrong intention that both sides share, nor a
wrong reason for a right answer. The walk of a WebSocket connection showed a
refusal that named a section of the RFC which does not forbid it.

### Where it lives

A package's specification is part of its tests: `tests/spec/<topic>.wado` where
a tool shares it, and otherwise the test file itself. The tool that walks it is
in `tools/`. The compiler's are the functions in `rules/`, which the language's
specification quotes.

### The implementation does not call it

An implementation that ran the specification could not disagree with it, so an
error in one would be an error in both, and nothing would show it.

### Proof is the last step, not the first

The same statement can be checked on examples, on every small input, on random
inputs, and by a proof. Each step costs more than the one before. A proof is for
where a rare mistake costs much, as in `core:deflate`, which `lean/` holds to
its RFCs.

## Open Questions

### Should `wado test` break the implementation itself?

The survivors above were worth more than any other step, and they came from a
script that replaces text. It compiled the package once for each break, which
took minutes for a file of 500 lines, and 15 of its 164 breaks did not compile.
A package's author has no such script.

The compiler knows the types, so it could make only breaks that compile, and
build all of them into one module that a switch selects between. What is not
settled:

- whether a language's test command should carry this at all;
- which breaks are worth making;
- how a survivor that was explained is recorded, so that the next run shows only
  new ones;
- what a run costs on a large package.

### Should a `test` take parameters?

A test today builds its own inputs. Unidiff's needed 98 lines to enumerate and
draw them, and WebSocket's needed a search over states instead. A `test` that
declares what it needs could leave the enumerating, the drawing, the seed and
the shortening of a failure to the runner. Two trials that share no code are too
few to say what such a test would declare.

## Known Gaps

- A specification of a package is not quoted by its documents, as `rules/` is by
  the language's specification. A document may restate it and drift.
- The visibility rule has not been judged by breaking the compiler.
- Nothing marks a specification apart from other tests, so a change that weakens
  one does not stand out for review.
