# One Inference Context: Equations and Obligations

## Context

[WEP: Omitted Type Arguments](./wep-2026-11-19-omitted-type-arguments.md) made
an omitted type argument an inference variable, and taught the trait solver to
answer "not yet known" about a type holding one. Three reviews of that work
then found defects one at a time, and each round found new ones of the same
kinds:

| Defect found                                                                      | What the site lacked                     |
| --------------------------------------------------------------------------------- | ---------------------------------------- |
| An impl chosen at an open receiver never had its bound checked                    | a place to leave the bound until settled |
| A subscript refused a bound on a variable instead of waiting for it               | the same                                 |
| A `_` in a turbofish reached an instance as `unknown`, and crashed monomorphizing | a variable for what the source wrote     |
| `Tree::eq(&Tree::Empty, &Tree::Empty)` reported its one unknown twice             | a way to join two variables              |
| `let n: i64 = b[0]` left `b`'s argument unsettled                                 | the same                                 |
| One fault was reported twice, or not at all once a variable was closed            | one report per unknown                   |

The cause is not any one site. The elaborator checks each expression where it
meets it, and a variable was added to that design afterwards. Every site that
reads a type must now pick, by itself, among five treatments: answer yes or
no, answer in three values, leave the check for later, settle the variable,
or close it behind a report. A site that picks wrong, or was written before
variables existed, is the next finding.

The machinery reflects this. `InferHoleTable` holds eight kinds of deferred
record (solutions, blames, bounds, mismatches, projection links, unwalked
defaults, commitments, deferred checks), each with its own rule for when it is
asked again. `unify` never fails: it keeps the first answer and drops a
conflict silently, so a conflict surfaces later as a deferred check. A call's
argument settles only the variables the callee itself minted, so two variables
that must be one type stay two.

## Decision

Each body is elaborated against one inference context. A site reaches the
context through four operations only, and the context, not the site, decides
what is known.

### Variables

A variable is created where the source leaves a type to inference: an omitted
type argument or a `_` the source writes. It records its origin, the span and
the sentence it reports if never settled.

A `_` may stand at any depth of any type an expression writes: a turbofish, a
struct literal's, a `let` annotation, an `as` target. This is Rust's reach. It
widens what the language accepted before, where only a whole turbofish slot
took one.

Variables are kept in a union-find. Two variables found equal become one, and
the root carries both origins. A variable is settled once; settling it again to
another type is a mismatch at the second cause.

### Numeric literals

A numeric literal is not one of the body's variables. It takes its type within
the expression it is written in, and its default where nothing there answers
it, as
[the specification](./spec-literals.md#where-a-literals-context-ends) states. A
later statement never retypes it.

Rust leaves a literal open until the body ends, so a later use settles it. That
was this WEP's first design, and it was dropped for three reasons:

- A later line would change what an earlier one computes. In
  `let b = put(none(), 2_000_000_000)`, then `b.v.unwrap() + b.v.unwrap()`, then
  `take64(b)`, the last line makes the sum `i64` and stops it overflowing. An
  omitted type argument has no default, so settling it late only accepts a
  program that was refused. A literal has one, so settling it late changes a
  program that already compiled.
- What it buys is an annotation saved: `let mut xs: List<i64> = []` in place of
  `let mut xs = empty()` before `xs.push(5)`. Nothing in the repository needed
  it.
- Every site that reads a type would have to meet an open literal, and each
  would choose alone between waiting and defaulting. That is the defect this
  WEP removes. Leaving literals open broke 114 fixtures at sites that read a
  head (a `for-of` over `0..<n`, `==` on `Option<T>`, an inherent method, a
  subscript, a template hole). Rust's users meet the same thing as "can't call
  method on ambiguous numeric type", reported far from the literal.

### `equate(a, b, cause)`

`equate` makes two types one. Where one side is a variable, it settles; where
both are, they join; where the heads differ, the cause reports a mismatch. It
replaces every way a site settles a variable today (`solve_infer_holes_against`,
`chain_infer_var`, `solve_infer_var`) and the deferred check: a check whose
sides hold variables is an equation, and holds or fails when they settle.

### `coerce(actual, expected, cause)`

A value flowing into a slot is coerced: an argument, an annotated `let`, an
assignment, a return, a field. The coercions are those the language defines
(`&mut T` to `&T`, `!` to anything, `Option<!>` widening, a literal into a
collection). A coercion is chosen by the heads of the two types. Where either
head is still a variable, no coercion can be chosen, and the site equates the
two, as Rust does.

### `require(obligation, cause)`

Every trait question is an obligation: a bound `T: Trait<Args>`, an associated
type `<T as Trait>::Assoc == U`, and the selection of the impl a method call, a
static, a subscript or an operator dispatches to. The context keeps them in one
queue and asks the solver about each in three values:

- holds: it is discharged. Selecting an impl equates what the impl's target
  writes, and requires the impl's bounds.
- fails: the cause reports it.
- not yet known: it stays queued.

The queue is asked again after each equation that settles a variable it reads,
until nothing changes. A selection commits under the rule of the previous WEP:
one candidate left, whose target meets the receiver at every instance.

A selection not yet known types its site by the trait's declaration of the
method, with `Self` the receiver. Once the impl is selected, its signature is
held to those types. A comparison operator answers `bool` whichever impl it
selects. Any other operator and a subscript answer the trait's `Output`, a
variable until the impl is selected. A static call on a receiver spelled
without its arguments (`Bx::make()`) is asked at the instance whose arguments
are variables. A site waits only where:

- the receiver's head is known: a bare variable, or a projection off an open
  variable, needs its head resolved first;
- every candidate is of one trait, or the one candidate is an inherent method,
  whose signature then types the site and names no pack still open;
- the trait's declaration reads no associated type and no type parameter of its
  own;
- a static call omits no default.

Elsewhere an undecided selection reports at once that the receiver needs an
annotation. A method call that waited reports the same where another
declaration than the one that typed it answers at the instance: the receiver's
mode, the defaults and the method's reach were read off the first.

### `resolve_head(ty, cause)`

Some sites need a type's head before they can go on: a method name is looked
up on it, a field is read from it. The site asks the context to resolve the
head. The context runs the queue first. A head still a variable after that is
reported at the cause as needing an annotation, and the variable is closed so
nothing reports it again.

### End of the body

When the body ends, the queue runs to its fixed point. Then:

- each obligation left is reported at its cause;
- each root variable left unsettled is reported once, by the origin of the
  earliest variable joined into it, unless a mismatch already covers it;
- every recorded fact is written back with its variables replaced, as
  `finalize_infer_holes` does today.

### What goes

The deferred machinery that exists only because sites decide alone:
`DeferredCheck`, the deferred impl bound paths, `Commitment` and `commit_to`, `close_infer_var` and `close_uninferred`,
and every branch that tests a type for `unknown` standing for an omitted
argument. `unknown` remains only as error recovery.

## Roadmap

Each step keeps every fixture passing and deletes what it replaces.

- [x] The union-find variable store with origins, behind the current API.
- [x] `equate` at every site that checks a value against a slot. Two variables
  found equal report once.
- [x] `equate` in place of the `solve_*` family.
- [x] One obligation queue holds bounds, projection links, commitments and the
  checks `equate` leaves undecided. It is asked again each time a variable
  settles, so a site that needs a head finds it at its fixed point.
- [x] Method, static, subscript and operator selection are obligations. A
  selection not yet known stays queued until the body's end
  (`Obligation::Pending`), so a later use settles which impl a call on
  `Box<_>` reaches, and `a.eq(&a)` and `a == a` select alike.
- [x] A selection asks an impl's bounds in three values (`Unsettled::MayHold`):
  one an open variable may yet meet keeps the candidate, and the selected impl
  requires it (`require_selected_impl_bounds`). This replaces standing a
  variable awaiting its report in as the error type, which met every bound.
- [x] A numeric literal keeps its type within its expression (see Numeric
  literals). Within a call, a literal at a slot that an associated-type
  equality on another slot names answers last, so `f(1, 2)` for
  `fn f<A: Src<Item = B>, B>(a: A, b: B)` takes `B` from `i32`'s `Src::Item`.
  A call links its slots' equalities (`Obligation::Projection`) before its
  arguments resolve, and settles a variable one of them answers after the rest,
  whatever the argument order. An operation over literals waits as a literal
  does.
- [x] A `_` below a call's turbofish slot, and any `_` in a struct literal's
  turbofish, is a variable (`InferHoleTable::written`), minted afresh each time
  its expression is elaborated. A slot meets it as it meets a written type, and
  an unsettled one reports as its slot would. The call counts it among its own
  variables, so a literal under it waits for the expected type. A struct
  literal's turbofish names its slots, as a call's does.
- [x] A `_` standing for a whole turbofish slot, or anywhere in a path's type
  argument, is a variable. A call's slot meets it, and the solve counts it
  among its own variables. A static call (its receiver and its own slots, a
  newtype's inherited static read at the base) and a case path meet the
  expected type before their arguments are typed, so a literal under a `_`
  waits for it. A case path's `_` for a whole slot is that slot omitted
  (`omit_bare_written_holes`), which the construction infers and reports, and
  so is a trait turbofish of nothing but `_`. A function value's `_` is
  settled by the expected `fn` type, as an omitted turbofish is. A `_` in a
  trait turbofish admits every impl it fits, and settles as any selection's
  variable does.
  An associated constant's prefix reads no argument, so its `_`s ask for
  nothing. Wherever it sits, an unsettled `_` reports as its slot would, and
  an expression that reports its own error leaves its `_`s unreported. A check
  whose types part around a `_` reports the mismatch at once.
- [x] A `_` in a `let` annotation and after `as` is a variable. A cast's is
  settled by the expected type and the operand at the cast, and reported
  there where they leave it open, since the cast judges its conversion then.
- [x] A call's type arguments are solved in the context, not apart from it.
  The call instantiates the callee's slots once, as the context's variables.
  The turbofish is equated with them where it is read. The expected type
  reaches the declared return before the arguments are typed, and each
  argument is typed against its parameter and coerced into it. A numeric
  literal waits for the call as it does now, and a `!` argument is coerced, so
  it binds nothing. `InferCtx`, its tiers and every second solve of the same
  call are deleted. Free functions, builtins, static calls, methods, struct
  literals and variant cases all take this one path. A written turbofish
  still keeps its own list: `merge_turbofish_type_args` fills the slots it
  left unwritten from the call's answers, and equates each `_` with its
  answer.
- [x] A pack slot is instantiated as a pack variable, answered by a list of
  types, so nothing patches a pack the instantiation left rigid.
- [x] A variable carries its origin: the slot it stands for, the declaration
  that owns it, or the `_` the source wrote, and where. Its report is read
  from the origin, not from a side table. A report equates every variable it
  covers with the error type, which settles them without a word. A report
  covers a variable whose origin it spans, and one minted in the innermost
  statement the report points into. What
  separately closes or blames a variable after a report goes.
- [x] The context is per body rather than per module, and so are the facts it
  writes back. A variable cannot outlive its body.

## Known gaps

- A trait-qualified call does not read the expected type while its selection
  is undecided. `let y: List<i32> = Mk::<_, Self = S>::mk()` and
  `Mk::<_>::mk(&s)` stay unsettled where the unqualified `s.mk()` selects by
  the annotation.

- An anonymous struct literal's fields must be settled by the literal itself:
  one field may answer another's slot, in either order. What settles only
  after the literal is reported all the same:
  - the rest of the statement, as in `same({ a: none() }.a, x)`;
  - a numeric literal's default, as in `{ b: x.unwrap_or(0) }` where `x` is
    an open `Option<T>`;
  - a numeric literal field, which takes its default where the literal ends, as
    in `Pair { a: { v: 1 }, b: { v: 2 as i64 } }`, whose fields share one
    parameter;
  - a field of an enclosing literal written after a nested one, as in
    `{ a: { b: x }, c: takes_i32(x) }`.

- A struct literal answers a parameter none of its fields mentions where it
  stands: from the type expected there, else the parameter's default. With
  `struct Ph<T, P> { a: T }`, `same(Ph { a: 1 }, p)` asks for `P` although
  `p` settles it, where `same(p, Ph { a: 1 })` compiles.

- A comparison on a derived impl does not wait for its operand. With `x` an
  open `Option<T>`, `let b = x == x;` is refused as not implementing `Eq`,
  though a later statement settles `T` to a type that does.

- One bad argument can be reported twice. In `let e: Bx<String> = Bx::new(5)`
  the argument is reported against the parameter, and the call's result
  against the annotation.

- A mismatch at a later statement does not name the literal whose default
  caused it. In `let b = put(none(), 5)` followed by `take64(b)`, the report
  reads `expected 'Bx<i64>', found 'Bx<i32>'` at `take64(b)`. By then `b`'s
  type is `Bx<i32>`, which no longer says where its `i32` came from.
