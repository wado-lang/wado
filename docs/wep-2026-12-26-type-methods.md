# WEP: A Type's Methods — `pub impl` Gives Them, Imports Do Not

Status: not implemented yet. The specification states the rules this replaces
until the [roadmap](#roadmap) reaches each one.

## Context

`impl Tr for X` does two things today. It says that `X` implements `Tr`, and it
puts `Tr`'s methods after the dot on every `X`. Wado took this from Rust. Four
costs come from the second half:

- A call depends on where it is written. A trait's method answers only where the
  trait is imported, so one line means two things in two modules.
- An unrelated change breaks a call. A module that imports one more trait, or a
  trait that gains one more method, makes `x.m()` ambiguous.
- An `internal` trait is no implementation detail. Its methods compete for a
  name on a public type, and moving an inherent method into it takes the method
  away from callers.
- A function becomes a trait only to be written after a dot. The caller then
  imports a trait it never names.

[Research: Who May Add a Method to a Type](./research-method-lookup.md) collects
how other languages meet these. Carbon has traits, written impls and an orphan
rule as Wado does, and separates the two acts.

## Decision

Implementing a trait and giving a type a method are two acts, and each is
written.

```wado
pub struct Table<K, V> { entries: List<[K, V]> }

internal trait MapLike<K, V> with () {
    fn lookup(&self, key: &K) -> Option<V>;
}

trait Dump with () {
    fn dump(&self) -> String;
}

// `lookup` is a public method of `Table`. `MapLike` stays internal.
pub impl<K: Eq, V> MapLike<K, V> for Table<K, V> {
    fn lookup(&self, key: &K) -> Option<V> {
        for let [k, v] of self.entries {
            if k == *key { return Option::Some(v); }
        }
        return null;
    }
}

// `Table` implements `Dump`, and gains no method.
impl<K, V> Dump for Table<K, V> {
    fn dump(&self) -> String { return `${self.entries.len()} entries`; }
}
```

| Written                             | Asks                                             |
| ----------------------------------- | ------------------------------------------------ |
| `x.m()`                             | which method of the type `m` is, then which impl |
| `x.Trait::m()`, `Trait::m(&x)`      | which impl of `Trait` runs                       |
| an operator, a call through a bound | which impl of the trait it names runs            |

No rule asks what the calling module imports.

[`rules/method_resolution.wado`](../rules/method_resolution.wado) states both
questions as functions, with an example of each case.

### What gives a type a method

- An inherent `impl X { … }` gives the methods written in it, each at its own
  visibility.
- A trait impl with a visibility gives every method of the trait, the default
  ones included, at that visibility. `pub`, `internal` and `internal("./p")` mean
  what they mean on a function.
- An impl the compiler derives gives its methods wherever the type is visible.
  So `a.cmp(&b)` works on a plain struct. A marker, as in `impl Ord for X;`, asks
  for the same derived impl and changes nothing here.
- A trait impl with no visibility gives none.

The visibility is the impl's, and the trait's does not cap it. A caller of
`x.m()` never names the trait.

"Method" covers a function with no `self` and an associated constant too.
`X::make()` is answered as `x.m()` is.

A visibility goes only on an impl whose target is a type its own package
defines. It is an error on an impl for another package's type and on a blanket
`impl<T: Bound> Tr for T`.

A trait impl holds what its trait declares and nothing else. A method the trait
does not declare is an error there, and so is a visibility on one method. A
helper of the impl goes in an inherent impl, private, or is a function. So a
type's methods come from its inherent impls and from the traits its visible
impls name, and a reader looks nowhere else.

A written impl that replaces a derived one gives a method only where it says so.
A type that writes its own `cmp` for callers writes `pub impl Ord for X`.

### Which method a name means

The method at the nearest link of the newtype chain. A newtype has its base's
methods, and one it is given itself hides the base's of that name.

Two written methods of one name on one type are an error where the type is
defined. The author leaves the visibility off one impl. Two impls of one trait
are one method, and a call may use it where either impl's visibility lets it. So
neither "an inherent method wins over a trait's" nor "two
traits are ambiguous" is a rule of a call.

A derived method gives way to a written one of its name. This is the rule that a
written impl wins over a derived one, applied to names. Without it a struct with
its own `hash` would be an error.

A method the call may not use still takes its name, and the call is an error.
Visibility decides whether a call is allowed, and never what it means. This
holds for a newtype too: a private method on it hides its base's public one from
every caller. Skipping the private one would give one call two meanings, inside
the module and outside it.

A type parameter has the methods its bounds declare. Where two bounds declare
one name, the call is an error, and `x.Trait::m()` says which.

### Which impl runs

The impl at the nearest link. Among those at one link, the impl whose target is
narrower than every other's. Otherwise the call is ambiguous.

One target is narrower than another when it reaches fewer types and none the
other does not. Bounds are left out of the comparison. The trait's arguments are
part of the target, so `impl Add<String> for Tag` is narrower than
`impl<R: Text> Add<R> for Tag`. Where a trait is implemented at several argument
lists, [the arguments select one](./wep-2026-12-26-argument-selection.md) before
this question is asked. This one rule replaces
the ranks for a variadic impl, an impl for a head and a value blanket. It puts
`impl<..T> Tr for [..T]` before `impl<T: Bound> Tr for T`, which today's order
does not.

Whether an impl has a visibility plays no part. So where `x.m()` means a method
of `Trait`, it runs what `x.Trait::m()` runs.

An unbounded `impl<T> Tr for T` is an impl like any other. Its target is every
type, so an impl for a named type or a tuple is narrower and runs instead. A
bounded `impl<T: Bound> Tr for T` has the same target, so where both apply the
call is ambiguous, as it is for two bounded ones.

### A generic body and its instances

A call in a generic body is checked against the impl that applies there, and an
instance runs the narrowest one that applies to it. The two agree on every type,
because a narrower impl may not bind an associated type differently:

> Where two impls of one trait apply to one type and one's target is narrower,
> both give each associated type the same type there.

Breaking this is an error at whichever impl sees the other. One always does. The
orphan rule puts an impl in its trait's package or in a package of a type it
names, and the packages of two impls that meet depend one on the other. A type
that needs another associated type is a newtype.

An instance may still be ambiguous where the body was not, when it meets the
bounds of two impls and neither target is narrower. The error stands at the call
that settles the instance, as one for an unmet bound does. An impl written for
that type settles it.

### `x.Trait::m()`

A trait's name may qualify a method after the dot. `x.Trait::m(args)` runs what
`Trait::m(&x, args)` runs, and treats `x` as `x.m()` does. `Trait` is a path as
anywhere else, so it may be a namespace's, `x.geo::Show::show()`, and may take
arguments, `x.Conv::<i32>::make()`. It must be visible and in scope, because it
is written.

This is how to call an impl that gives no method. A chain keeps its order, which
`Trait::m(&x)` would turn inside out.

### Extending another package's type

A function does it: `to_snake_case(name)`. A newtype with inherent methods does
it where the dot matters, since the newtype has its base's methods too. A trait
is for a bound.

## Consequences

- An author may move an inherent method into a trait, or make its trait `pub`
  later, and no caller changes.
- A library's new blanket impl cannot change which method a call in another
  package means.
- An author who forgets `pub` gives no method. Nothing guesses.
- A blanket impl in a trait's package gives no method to the types it reaches.
  Neither does a derivation a library writes over `Reflect*`.
- `String::from(e)` for a `From` impl outside `core` is
  `From::<Self = String>::from(e)`. `?` names the trait already and does not
  change.
- An unused import of a trait is one no name uses. A method call no longer counts.
- A new default method of a trait may collide with an inherent method in another
  package that writes `pub impl`. That package stops compiling, at the impl.

## Roadmap

Each step writes its rules into the specification in the same change.

- [ ] `x.Trait::m()` is accepted.
- [ ] A visibility is accepted on a trait impl, and the corpus writes it wherever
  a call relies on the method.
- [ ] A name is answered from the type's methods, and imports play no part. Two
  written methods of one name are an error at the definition.
- [ ] A trait impl that declares a method its trait does not, or writes a
  visibility on a method, is an error. This closes wado-lang/wado#1959, and
  `core:cbor` keeps its helpers in inherent impls.
- [ ] Impls are ordered by the narrower target alone, and an unbounded
  `impl<T> Tr for T` is accepted.
- [ ] A narrower impl that binds an associated type differently is an error at
  the impl, and the check at each instance is gone.

## Supersedes

Once the roadmap lands:

- [Trait Resolution](./wep-2026-09-01-trait-resolution.md): its scope gate and
  its order. Its rules on a bound's arguments and on what a target reaches stand.
- [Overload Resolution](./wep-2026-07-31-overload-resolution.md): the ambiguity
  of two traits on one receiver. Selection by arguments stands.
