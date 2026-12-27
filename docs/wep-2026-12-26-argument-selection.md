# WEP: Arguments Select One Argument List, or None

Status: not implemented yet. The specification states the rules this replaces
until the [roadmap](#roadmap) reaches each one.

## Context

One type may implement one trait at several argument lists, as `Index<i32>` and
`Index<RangeExclusive<i32>>` for `List<T>`. The call's arguments then select.
The specification gives that rule many parts:

- A list of the expressions that carry nothing to select on, such as `?`, a
  labeled block and a static call, whatever type they have.
- A range or a generic struct literal selects by its head alone.
- A function argument ranks the candidates: an exact effect row first, then an
  exact type.
- A closure's body is read early where the candidates differ in the row alone.
- The type expected of the result selects after the arguments, and is ignored
  where nothing fits it.

One principle holds them together: adding an impl must not silently change which
one an existing call means. So a literal's default type never selects, and
`f.take(42)` beside `Take<i32>` and `Take<i64>` is an error. Two other places
break the principle. Each call in the test below has one impl, and its literal is
an `i64` or a `u64`. Adding an impl for `i32` makes it an `i32`, with no
diagnostic:

```wado
use { debug_println } from "core:cli";

trait Sink<A> with () { fn sink(&self, a: A); }
trait Tag with () { fn tag(&self); }

struct F {}
struct Bx<T> { v: T }

impl Sink<i64> for F { fn sink(&self, a: i64) { debug_println(`i64 ${a}`); } }
impl Tag for Bx<u64> { fn tag(&self) { debug_println(`u64 ${self.v}`); } }

fn put<A, T: Sink<A>>(t: &T, a: A) { t.sink(a); }
fn wrap<T>(v: T) -> Bx<T> { return Bx { v }; }

test {
    let f = F {};
    put(&f, 1);        // `Sink<i64>`
    wrap(1).tag();     // `Bx<u64>`
}
```

Rust does this in all three places.

## Decision

A call asks three questions in order. This is the second. The first and the
third are in [A Type's Methods](./wep-2026-12-26-type-methods.md).

1. Which method does the name mean? It may be a trait's.
2. At which argument list of that trait?
3. Which impl at that list runs?

### The rule

> A list is possible when every argument could be passed at it and its result
> could be used where the call stands. An impl is left when it answers at a
> possible list. One impl must be left, or several that all answer at one list.

- Where one impl is left, the call is checked against its signature, as a call
  of a generic function is. That settles what the arguments leave open.
- Where several impls are left and all answer at one list, the third question
  chooses among them.
- Where several impls are left and answer at different lists, the call is an
  error. It names the lists, and the argument whose type is open.
- Where no impl is left, the call is an error that names the lists there are.

Nothing ranks one list above another, one argument above another, or an
argument above the result. So adding an impl may make a call an error, and never
moves it to another list.

[`rules/argument_selection.wado`](../rules/argument_selection.wado) states the
rule as a function, with an example of each case. The test beside it asks the
compiler the same questions, and
[records](../rules/argument_selection.differences.txt) the calls where the two
differ.

### What an argument could be passed at

An argument is typed as if nothing were expected of it. What its type leaves
open is open here. The argument could be passed at a list when some way to
settle the open parts converts it to the parameter, by the conversions any
argument has.

No kind of expression has a rule of its own:

| Argument                                | What is open                                   |
| --------------------------------------- | ---------------------------------------------- |
| a local, a call, a block, `x?`, `0..<n` | nothing, where its type is known               |
| `42`                                    | which number type                              |
| `"a"`, `[1, 2]`, `{ x: 1 }`, `null`     | which of the types such a literal may have     |
| a call whose own list is open           | which of its lists, and so its result          |
| a closure with an untyped parameter     | the parameter, and so the result and the row   |
| any other closure                       | nothing: its body gives its result and its row |

A literal's default type is not asked. It is a type nothing in the program
states, so it may complete a call but not choose one.

A function that performs nothing could be passed at `Take<fn()>` and at
`Take<fn() with Stdout>`. The call is an error where both exist, and
`x.Take::<fn()>::take(f)` says which.

### Where it applies

The question is one, so the answer is one, wherever a trait's list is not
written:

- a method call, a static call `Type::m(…)`, and `x.Trait::m(…)` with no
  turbofish on the trait
- an operator, whose right operand is the argument, and a subscript, whose key is
- a call through bounds, `T: Take<A> + Take<B>`, where the bounds stand for the
  impls
- a bound whose argument the call leaves open, as `Sink<A>` in `put` above

An impl inherited along a newtype chain takes part as one written for the
newtype does. The list is settled before the nearest link is asked for.

### The receiver is not asked

The impls settle nothing in the receiver's type. That is the rule today, with an
exception for a numeric literal, and the exception goes. A literal in a receiver
takes its type from the rest of its expression, or its default. So
`wrap(1).tag()` asks for `Bx<i32>`, and `wrap(1 as u64).tag()` says otherwise.

An operator still types a literal operand from the other one, before any impl is
asked for.

### What does not overload

A free function, an inherent method and a trait's method each have one
declaration of a name. The number of arguments never selects. Two traits never
compete, because the first question has settled the trait.

## Consequences

- `W::from(x)` reaches `impl<T: Display> From<T> for W`, as any impl.
- `sink.accept(two.first())`, where `first` is itself open, selects by what both
  calls admit together.
- `take(0..<n)` tells `Take<RangeExclusive<i32>>` from
  `Take<RangeExclusive<i64>>`.
- `put(&f, 1)` is an error once `Sink<i32>` stands beside `Sink<i64>`.
- A closure with an untyped parameter never selects by its body, even where the
  candidates agree on that parameter.
- No impl in the repository but a fixture's writes a function type as a trait's
  argument, so no code loses the ranking.

## Roadmap

Each step writes its rules into the specification in the same change, and takes
the calls it settles out of the record. The record is empty at the end.

- [ ] A literal that a bound's argument leaves open takes no default there. One
  impl completes it, and impls at different lists make the call an error.
- [ ] A numeric literal in a receiver is not settled by an impl.
- [ ] An argument's type selects whatever expression has it, and a range by its
  whole type.
- [ ] An argument that is itself an open call is settled together with the call
  it is passed to.
- [ ] The result takes part beside the arguments, on an operator and at an impl
  that leaves the list open too.
- [ ] A function argument may perform less than the parameter allows through a
  bound and as a subscript's key, as it may in a method call.
- [ ] The ranks on a function argument are gone.

## Supersedes

Once the roadmap lands:

- [Overload Resolution](./wep-2026-07-31-overload-resolution.md): its argument
  classes, its ranks and its known gaps.
- [Omitted Type Arguments](./wep-2026-11-19-omitted-type-arguments.md): that one
  impl settles a literal in a receiver.
