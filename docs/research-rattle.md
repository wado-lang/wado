# Research: Rattle, and What Wado Can Take From It

Rattle is a Rust-like language whose functions carry contracts that a proof
assistant checks. Anthropic published it as a research preview, Apache-2.0
licensed, at `anthropics/rattle`, and does not maintain it further. This survey
records its ideas that bear on Wado's contracts, refined types and effects. It
was written from Rattle's documentation and source at commit `3237c1496`, read
on 2026-12-20, and it feeds no WEP yet.

This document is the clean-room boundary. It states ideas, rules and their
reasons in its own words, and quotes no Rattle code. Work that builds on it
reads this document and Wado's specification, not Rattle.

## What Rattle is

A Rattle function states `requires` and `ensures` clauses, written in AnTT, a
dependently typed proof assistant. A clause sees mathematical values: an
unsigned integer is a natural number, a vector is a list, and a `&mut` is two
values, the one at the call and the one its lender gets back. The compiler
turns each function into proof obligations over its mid-level IR. It discharges
the part about ownership itself, from the borrow checker's answer, and leaves
the part about values to the author as named goals. A default tactic closes the
routine goals, and the author answers the rest in separate proof files.

A build that proves every crate yields a verdict: the executable has no
undefined behavior and meets `main`'s contract, given a trusted base that is
listed in full. The backend is itself verified against a model of x86-64 and
Linux. A build may skip the proofs, and then it guarantees nothing, not even
the safety of safe code.

## Ideas, and where Wado stands

Each entry says what Rattle does, what Wado does today, and what the idea could
mean for Wado. None of the last is decided.

### The compiler proves ownership, the author proves values

Rattle splits each function's obligations in two. Typing rules chosen from the
borrow checker's state prove that memory is used safely, and they never mention
a value or a clause. What is left is a list of goals about values, each with a
stable name and the facts known at that point. A goal is named after the step
that raised it and the variable it binds, so an edit elsewhere renames nothing.

Wado has no borrow checker to prove ownership; GC and value semantics make
memory safe by construction. The split still applies one level up. A contract
obligation that the optimizer discharges is the mechanical part, and the
`vouched` marker is the author's answer to the rest. Rattle's stable goal names
suggest that a discharged or open obligation can be reported by a name that
survives edits, so a remark, a test or a future proof can refer to one.

### Every partial operator states its precondition

In Rattle, `+`, `-`, `*` must not overflow, `/` and `%` need a nonzero divisor,
a shift amount must be below the width, an index must be in bounds, a slice
must end on character boundaries, an `as` must fit, and float arithmetic must
not yield NaN. Each is a proof obligation, and nothing checks it at run time.
Code that wants another meaning says so by name: a wrapping method, or a float
type that admits NaN. A cast that saturates is a separate method.

Wado decides each of these by the operator's own rule: integer arithmetic
wraps, division by zero traps, and indexing checks its contract
([Overflow and Division by Zero](./spec-expressions.md#overflow-and-division-by-zero)).
The idea for Wado is the uniformity, not the proof: an operator that traps
could state its precondition as a `contract`, so a trap, a remark that the
optimizer kept its check, and a refined type that discharges it all read one
clause.

### What a function may do, as marks with a crate default

Rattle marks a function `#[never_panics]` or `#[total]` (never panics and
always ends), and a crate sets either as the default for every function in it.
`panics_only_if` and `total_if` replace the mark with a condition. Unmarked, a
function is still free of undefined behavior and does no I/O of its own, but
may panic or run forever. `#[unconfined]` lets a function perform any I/O.

A generic function's mark assumes the same mark of its bounds' methods, so
`#[total]` over `T: Ord` promises termination only where `T`'s `cmp` ends.
Rattle names that dependency in a condition, so a caller with a total `T`
proves termination and one with a partial `T` does not.

Beyond the marks, a function may state a limit on what it does: panics, system
calls, thread spawns, waits, page mapping, the heap's abort. A module-level
table sets such a limit for every function under a path, and a call whose
callee may do more than the caller's limit becomes a goal.

Wado's effect system already states what a function may do, and a function
without `with` performs none
([A Function Without `with` Performs No Effects](./wep-2026-09-30-effect-free-functions.md)).
Rattle lists unifying its marks with an effect system as an open question. Wado
has the effect system and lacks the marks. A trap and non-termination are not
effects in Wado today, so `with ()` says nothing about either. Two things carry
over:

- A function could declare that it never traps, with the same rule as Rattle's
  for generics: the declaration holds where its bounds' methods hold it too.
- A module or package default for a property, overridable per function, keeps
  the annotation off every function in a library that has the property
  throughout.

### One spec, and every clause is sugar for it

A Rattle function's contract is one predicate over its run. `requires`,
`ensures`, the marks and the limits each desugar to a part of it, and a table
says which. A clause may also have a name, which a caller's facts and a goal's
name use.

Wado's `contract` clauses each carry an optional message. A name serves a
different reader: a tool, a remark or a test refers to one clause of several.
The desugaring table is the more useful half. It lets the specification state
every clause kind by what it adds to one meaning, so a new kind cannot
contradict the others.

### Postconditions and the two values of a `&mut`

Rattle has `ensures`, and a clause about a `&mut` parameter names both its
value at the call and its value when the borrow ends. Its compiler builds the
second from the lent place's last value, which needs no separation logic.

Wado decided that a contract states inputs only
([A contract states inputs only](./wep-2026-10-06-contract-checks.md#a-contract-states-inputs-only)):
a caller cannot vouch for a callee's obligation, and a guarantee about a result
is better carried by a type. Rattle does not contradict that reasoning, because
its `ensures` is proved, not checked. It shows what a postcondition costs once
it is static: a name for a reference's last value, and rules that keep a
precondition from reading it. Rattle refuses a precondition that names that
last value, since such a clause can make the contract empty, and its own audit
lists the forms the check misses.

### Type invariants are checked as late as possible

A Rattle struct states its invariant as a ghost field. Code that builds or
changes such a value proves the invariant; code that holds one assumes it. The
proof is asked for as late as possible: just before a changed value is used
whole, before a reference to it is discarded, and before an `await`. A loop
that changes one field therefore keeps only what its own invariant states. A
separate `Model` trait says what a clause sees of the type: a number in place
of its fields, or a list in place of a buffer and a length.

Wado's [Refined Types](./wep-2026-10-25-refined-types.md) check a clause where
a value enters the type, and a `&mut` does not widen, which closes Ada's hole
of a predicate unchecked under in-place modification. Rattle's rule is the
alternative for a type whose fields change one at a time: check when the value
is next used whole or when the borrow that changed it ends. It bears on the
refined types' known gap about a base that reaches shared state, and on a
`struct` whose invariant spans fields. The `Model` idea bears on what a clause
may name: a type could offer a view for its clauses distinct from its fields,
so a public contract need not name a private field.

### A hint inside the body is not part of the contract

Rattle's `prove!` states an intermediate fact in a function's body. It adds a
goal, later goals may use its fact, and it is never run and is no part of any
theorem. Rattle's threat model says to put what must hold in a contract,
because only the untrusted proof generator reads the hint.

Wado has no form that states a fact without checking it. An `assert` is
checked in every build, so a false one traps rather than misleads
([Assertions](./spec-assertions.md)). A `vouched` call skips a check only in a
build that does not check contracts, and even there the compiler does not
assume the condition holds
([A skipped check is not an assumption](./wep-2026-10-06-contract-checks.md#a-skipped-check-is-not-an-assumption)).
Rattle's hint is harmless because the proof checker proves it as a goal before
anything uses it. Wado has no such checker.

### The reader reviews contracts, not proofs

Rattle's crate layout puts code and contracts in `src/`, the definitions
contracts use in `specs/`, and proofs in `proofs/`. Its threat model says a
reader who trusts the checker reads `src/` and `specs/` and never `proofs/`.
The proofs' author is the adversary: careless, lazy or looking for a shortcut.
So a proof cannot leave a hole, declare an axiom, or be named by a spec.

Wado has no proofs. Contract Checks considered a marker for calls the compiler
proves and did not adopt it
([No `proven` marker](./wep-2026-10-06-contract-checks.md#no-proven-marker)).
Any future proof mechanism would face Rattle's constraint: a reader of the
signature must not need to read the proof, so a proof could only discharge an
obligation the source states, never add or weaken one.

### A contract can say less than it reads

Rattle's threat model lists, at length, contracts the compiler accepts with no
warning that say less than they appear to. The largest class is a name in a
pattern that binds instead of matching: a constant, a variant written with its
type, a literal with a suffix or a sign, a constructor not in scope. Others
come from a renamed import, from a `-` that stops at zero, from a type that has
more values in a clause than in a program, and from an invariant that an
existential ignores.

Wado already settled the largest class for its own patterns
([A Bare Name in a Pattern Always Binds](./wep-2026-11-20-bare-names-bind.md)).
The rest is a checklist for any clause language Wado adds: each item is a way
for a clause to become vacuous without an error. Rattle gives two defenses that
carry over:

- To check what a contract says, restate the claim independently and have the
  checker confirm the two are equal.
- To check that a contract is not too weak, break the body on purpose and
  confirm the build refuses it. For Wado, where contracts are checked at run
  time, the equivalent is a test that calls outside the contract and expects a
  trap.

A clause about a hash is a smaller instance. A claim that "the result is the
file, or some collision happened" is always true, since some two inputs always
collide. A claim must name the two inputs that collide.

### What a build trusts is printed

A Rattle crate may use an axiom only if its build file lists it, every crate
above it must list it too, and the verdict prints every axiom it rests on. A
foreign function's contract is an axiom, so the same list holds it.

The nearest thing in Wado is a `vouched` call: a contract left to the caller's
word, checked only in a build that checks contracts, and never assumed. A
dependency's `vouched` calls are invisible to the package that uses it. The
idea for Wado is a report of what a build takes on trust: its `vouched` calls,
its dependencies' included, so a reader sees where a contract is left to a
caller's word.

### Linear by default, affine by `Drop`

A Rattle type is linear unless it has `Drop`: a value must be used up, and
letting one go out of scope is an error. A `for` loop drops its iterator, so
linear items are taken with a `while let`. A linear value cannot live across an
`await`, since the future may be dropped there.

Wado's types are copyable values, and `affine` is opt-in
([Affine Types](./spec-affine.md)). The `await` rule would bear on any affine
value that must not be dropped silently, if Wado added one.

### Several orders on one type, held by the type

Any Rattle crate may add a named impl beside a type's default one, such as a
second order on a point. A function takes a named impl through its bounds, and
a collection whose contents depend on an impl holds that impl in its type, so a
set ordered one way and a set ordered another are different types.

Wado decided on one order per type
([One Order per Type](./wep-2026-09-23-comparison-traits.md)). Rattle's
experience records the cost of the other choice: a type must ask to hold its
impl, two routes to one impl make two types, generic code names extra bounds,
and a lookup whose own bounds fall back to the default silently uses another
order. Rattle refuses each case it found where the chosen impl and the one that
runs could differ, and still lists a map in its Rust dialect that can end up
with repeated keys.

### Closures: inferred preconditions, and a bound for the unconditional

A Rattle closure without clauses gets a contract inferred from its body: it
requires what the body needs of its captures and arguments, and ensures what
the body returns. A bound `F: Unconditional` admits only a closure whose call
has no precondition, so calling it raises no goal.

Wado infers a closure's effects from its body
([Effects Through Closures and Iterators](./wep-2026-10-11-effects-through-closures.md)).
Contracts could follow the same path: a closure's precondition inferred from
the contracts its body calls, and a function type that admits only closures
whose calls are unconditional.

### A dialect is a record of settings

Rattle's Rust dialect is sugar over plain Rattle. Each module has one record of
settings, filled from the crate's edition and overridden by the module's
dialect: implicit drops, checked operators that abort, lossy casts, and so on.
Every later pass sees only the settings, never the dialect's name. A module can
call across dialects, since both lower to one core.

For Wado, this could be the shape of editions: a module's edition picks a
record of named settings, and only the front end reads the edition.

### Deadlock freedom by levels

A Rattle mutex may carry a level, a ghost argument. A proof shows that locks
are taken from the highest level to the lowest and that each guard is
released. While such a lock is held, every call must be total, which catches
taking it again. Only a program whose `main` is total is proved free of
deadlock. Wado's workers communicate by messages
([Workers and Messages](./spec-workers.md)), so this applies only if Wado gains
shared locks.

### Generic code proved once

Rattle compiles a generic function once, passing its types' sizes and methods
at run time, as Swift does, and specializes only as an optimization. It proves
the function once, for every type meeting its bounds. Wado monomorphizes, and
a contract is checked per instantiation. A static check of a generic
function's contracts would face Rattle's choice: prove once over the bounds, or
once per instantiation.

## What Rattle's documentation says went wrong

Rattle's own accounts of its weaknesses are the useful half for Wado.

- Contracts mislead. The list above grew from an audit that found dozens of
  front-end and contract bugs. The documentation expects more.
- Proofs take effort out of proportion to the code. The guide for agents
  expects twenty build runs or more per crate, and the proofs of a crate with
  3,000 generated functions approach the checker's step limit. A proof that is
  generated sometimes fails to check, reported as a compiler bug.
- A proved program may still do nothing. One that always overflows its stack
  meets any contract, since the backend's theorem allows a stack overflow at
  any call.
- What the compiler computes at compile time is run, not proved, so its calls
  prove no precondition.
- The verdict covers one choice of features, debug assertions and edition, and
  does not record which.

## Candidates for Wado

These are ordered by how directly they extend what Wado already decided. Each
is a proposal for the human to adopt or refuse.

1. A report of what a build takes on trust: its `vouched` calls, dependencies
   included.
2. Every operator that traps states its precondition as a `contract`, so the
   trap, the remark and a refined type read one clause.
3. A declaration that a function never traps, conditional on its bounds, with
   a module or package default.
4. Contract inference for closures, and a function type admitting only
   closures whose calls have no precondition.
5. A late check of a struct invariant, for a type whose fields change one at a
   time, as an alternative in the refined types' known gaps.
6. A checklist of vacuous clause forms, held by a lint, for any clause
   language Wado adds.
