# WEP: Variance Inferred from Where a Parameter Appears

> [WEP: Second-Class References](./wep-2026-12-22-second-class-references.md)
> leaves one closure type, `fn`. What follows on `fn <: fn mut` and `is_mut`
> concerns no type of the language; the rest stands.

## Context

Wado has three subtype relations: `fn <: fn mut`, a resource `Child <: Parent`
under `extends`, and a function type whose effect row is narrower than
another's. Each holds where a value converts, and nowhere inside another type:
[the specification](./spec-components.md#subtyping) makes every generic type, a
tuple's elements, a struct's fields and a function type's parts invariant.

That rule is stricter than soundness asks. It guards against a write installing
a parent where a child is required, but in Wado a write can reach another value
only through a reference. Passing `W<fn()>` where `W<fn mut()>` is expected
passes a copy, and nothing written into the copy reaches the original. Only
`&mut T` and `Shared<T>` write back.

The cost shows wherever a generic type holds a subtype:

- A closure-bound parameter keeps the argument's own `fn` or `fn mut`
  (issue #3074). A field that stores what such a function returns must spell
  the same one: `walk_dir` given a `fn` closure returns a
  `Walk<fn(&WalkEntry) -> bool>`, which a `Walk<fn mut(&WalkEntry) -> bool>`
  field refuses.
- A list of children reaches a list of parents only by rebuilding it:
  `r.map(|el| el as Node)`, one conversion per element, for a value that would
  have been correct as it was.

A subtype relation must also be free at run time. The erasure keeps `is_mut` on
a function type, so a `W<fn()>` and a `W<fn mut()>` lower to two Wasm struct
types. A checker that admitted one where the other is expected would hand the
code generator a value of the wrong Wasm type.

Rust infers variance from a type's fields and has no annotations. Its users'
complaint is that a change to a private field changes a public type's variance,
and with it what compiles downstream.

## Decision

### Variance is inferred

Each type parameter of a `struct`, `variant` or newtype takes its variance from
the positions where the declaration names it:

| Position                                                      | Variance      |
| ------------------------------------------------------------- | ------------- |
| A field, a payload, an element of a tuple, `List` or `Option` | covariant     |
| The referent of a `&T`                                        | covariant     |
| A parameter of a function type                                | contravariant |
| The result of a function type                                 | covariant     |
| The referent of a `&mut T` or a `Shared<T>`                   | invariant     |
| An argument of a projection (`T::Item`)                       | invariant     |

A position inside another declaration's argument composes with that
declaration's variance there: under a covariant argument it keeps its own,
under a contravariant one it flips, and under an invariant one it is
invariant. So `T` in a field `Consumer<T>`, where `Consumer` holds a `fn(T)`,
is contravariant.

A parameter named in several positions takes their combination: two that agree
keep their variance, and two that differ make it invariant. A recursive
declaration is solved as a fixpoint. A parameter no position names is
invariant. A generic resource is invariant in every parameter: the host holds
its state, so no field says how it is used. `Future`, `Stream` and their
writable ends keep the variances [WEP: Resource
Inheritance](./wep-2026-04-28-resource-inheritance.md) gives them.

A function type itself follows the same table: contravariant in its
parameters and covariant in its result, the direction
[WEP: Resource Inheritance](./wep-2026-04-28-resource-inheritance.md#function-types)
states and leaves unbuilt.

There is no variance annotation.

### Every subtype relation is free at run time

A type and its subtype lower to the same Wasm type. The erasure drops what only
the checker reads: whether a function type is `fn mut`, as it already drops the
effect row, and which resource a handle is, beyond its being one. Where a type
argument is covariant, `W<Sub>` is then a `W<Super>` with no conversion,
whatever `W` holds.

`!` is no subtype of this kind inside another type: `fn() -> !` returns no Wasm
value and `fn() -> i32` one, so the two cannot share a type. A `!` reaches a
type only where a value converts, as it does today.

### One answer

The checker's subtype check reads the declaration's inferred variance, and
nothing else decides it. The representation asserts that two types the check
relates erase to one id, so a relation the checker admits and the code
generator cannot honour fails at compile time rather than producing invalid Wasm.

### A private field's variance is public

Inferred variance makes a private field's type part of the public API, as in
Rust. A change that narrows a parameter's variance breaks a downstream use that
relied on it. `wado doc` states each public type's variances, so the change
shows in the documentation diff.

## Roadmap

- [ ] Erase `is_mut` from function types, and which resource a handle type
  names inside a type argument, and assert that a type the check relates to
  another erases to the same id.
- [ ] Infer each declaration's variances, and make the subtype check read them
  in place of the blanket invariance.
- [ ] Move the variance rule into the specification, replacing the invariance
  rule in `spec-components.md` § Subtyping and the sentence on `fn <: fn mut`
  in `spec-functions.md` § Closure Types.
- [ ] State each public type's variances in `wado doc`.

## Known gaps

- `Option<!>` reaches `Option<T>` by rebuilding the value
  (`synthesis::widen`): the two lower to different Wasm types. It is a
  conversion, not a subtype relation of this WEP's kind, and stays one.
- A recursive declaration can satisfy the combination rule with more than one
  answer: `struct S<T> { a: T, b: Option<S<T>> }` is consistent as covariant
  and as invariant in `T`. Which solution the fixpoint takes is not decided.
