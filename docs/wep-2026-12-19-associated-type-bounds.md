# WEP: Associated Type Bounds, and the Indexing Traits on One Element Type

## Context

A bound can pin an associated type to a type, but it cannot bound one by a
trait. The specification states the pin: "A bound may pin an associated type
(`T: Mul<Output = T>`). The impl that answers it must bind that type as the pin
says." Nothing states the bound form, and `trait Sub: Base<Out: Eq>` is a parse
error.

The gap shows where a subtrait needs more of an associated type than its
supertrait asks. [WEP: Super Traits](./wep-2026-07-27-super-traits.md) leaves the
subtrait no way to say it: "`impl Sub for T` neither owes nor may bind an
associated type `Super` declares." The subtrait can only declare a second
associated type of its own, which nothing ties to the first.

The indexing traits are the case at hand. Each declares its own `Output`:

```wado
pub affine trait IndexValue<IndexType> with () {
    type Output;
    fn index_value(&self, index: IndexType) -> Self::Output;
}
pub affine trait IndexAssign<IndexType> with () {
    affine type Output;
    fn index_assign(&mut self, index: IndexType, value: Self::Output);
}
pub affine trait IndexRef<IndexType> with () {
    affine type Output: Ref;
    fn index_ref(&self, index: IndexType) -> &Self::Output;
}
pub affine trait IndexRefMut<IndexType> with () {
    affine type Output: RefMut;
    fn index_ref_mut(&mut self, index: IndexType) -> &mut Self::Output;
}
```

The four declarations name one element type, and a rule outside the traits holds
them to it. The specification reads: "The five traits are independent: a
container implements only the ones it supports. What it implements at one key
names one element type: the `Output` of each of `IndexValue`, `IndexAssign`,
`IndexRef` and `IndexRefMut` at that key is the same type, and an impl whose
`Output` differs from another's is a compile error." The compiler enforces that
sentence with a check of its own (`enforce_index_outputs_agree`), which compares
each indexing impl against the others on its target and on a newtype's base.

The same independence means that a bound `C: IndexRefMut<I>` does not let a
generic body read `&c[i]`, although every container that hands out a `&mut`
element can hand out a `&` one.

Rust has the feature: `T: Trait<Assoc: Bound>`, stabilized in Rust 1.79. Before
it, Rust wrote `where T::Assoc: Bound`, and a `where` clause on a trait's
associated type is not implied at the trait's use sites (rust-lang/rust#20671),
so every user of the trait repeated it. Rust's `IndexMut: Index` puts mutable
indexing under shared indexing, as this WEP does. Rust has no assignment through
an index, so a `HashMap` offers no `IndexMut` at all. Wado's `IndexAssign` keeps
that apart, so this WEP gives it no order under the other traits.

## Decision

### Associated type bounds

A bound may bound an associated type by traits: `T: Trait<Assoc: A + B>`. It
goes where a pin goes, among the bound's arguments after its positional ones,
and a bound may mix pins and bounds (`T: Trait<X = i32, Y: Eq>`).

It is checked like the pin. The impl that answers `T: Trait<Assoc: A>` must bind
`Assoc` to a type that implements `A`. An impl that does not is a compile error
wherever the bound is required.

It is implied, wherever it is written. A bound in scope that bounds `Assoc` by
`A` supplies `T::Assoc: A` to the body, as a bound on `Assoc`'s declaration
does. This holds on a type parameter, on a supertrait and on an associated type,
the three positions the specification lists for a bound. A supertrait clause
`trait Sub: Base<Out: Eq>` therefore supplies `T::Out: Eq` under `T: Sub`, and
asks it of every `impl Sub`. Implying it is what fixes the gap Rust's users
report against a `where` clause.

The bound adds to `Assoc`'s declared bounds and never removes one. A subtrait
narrows its supertrait's associated type this way, and does not redeclare it.

### A pinned type has the associated type's bounds

`H: Holder<Item = A>` says that `A` and `H::Item` are one type, so what holds of
one holds of the other. `A` has the bounds the trait declares on `Item`, and
those a bound in scope asks of `Item`, as in `H: Holder<Item = A, Item: Mark>`.
Without this, pinning a projection would take away methods the projection has.

Rust has half of it. It reads `Item: Mark` in a bound as `A: Mark`, and drops
the bound the trait declares: under `trait Holder { type Item: Mark; }`, the
method `h.get().mark()` compiles for `H: Holder` and not for
`H: Holder<Item = A>`, where the writer repeats `A: Mark`. Taking both halves
means that removing a bound from an associated type's declaration can break a
body that pins the type. It can already break one that does not.

A pin says the same of any type, so `H: Holder<Item = List<A>>` gives `List<A>`
the bounds. Giving them to a parameter alone would be an exception to explain.
They do not reach `A`: `impl<T: Mark> Mark for List<T>` asks `Mark` of the
element, and another impl of `Mark` for a list need not, so nothing can be read
back from the list to its element. The body then has two answers to
`List<A>: Mark`, the bound and that impl. The bound comes first, since the impl
would ask `A: Mark`, which the body does not know.

### Affinity: a mark where a type is introduced

A type's affinity is said where the type is introduced: on a type parameter, on
an associated type's declaration, and on a trait for its `Self`. Nothing has
said it before that place, so the place says it with the mark. Unmarked is not
affine, and `affine` admits an affine type as well.

An associated type bound introduces nothing. The associated type has its
affinity from its declaration, and the bound only adds to what the declaration
asks. It therefore reads no mark and applies no default: `Trait<Assoc: A>` adds
`A` and leaves `Assoc`'s affinity as declared. `affine` in an associated type
bound is a compile error: a bound never widens what a declaration asks.

An affine associated type is narrowed to not affine by a pin to a parameter
without the mark: `T: Trait<Assoc = A>, A`. The parameter introduces `A`, so its
mark is the one spelling of it. `Copyable`, the trait the compiler states of
every type that is not affine, stays internal to the standard library. A public
`Trait<Assoc: Copyable>` would be a second way to say what the pin says.

### The indexing traits on one element type

> Superseded by
> [WEP: Second-Class References](./wep-2026-12-22-second-class-references.md).

A trait `Index<I>` names the element type a container holds at key `I`, and
nothing else. The four traits that read or write the element are its subtraits,
and each bounds `Output` by what its access needs:

```wado
pub affine trait Index<IndexType> with () {
    affine type Output;
}
pub affine trait IndexValue<IndexType>: Index<IndexType, Output: Copyable> with () {
    fn index_value(&self, index: IndexType) -> Self::Output;
}
pub affine trait IndexAssign<IndexType>: Index<IndexType> with () {
    fn index_assign(&mut self, index: IndexType, value: Self::Output);
}
pub affine trait IndexRef<IndexType>: Index<IndexType, Output: Ref> with () {
    fn index_ref(&self, index: IndexType) -> &Self::Output;
}
pub affine trait IndexRefMut<IndexType>: IndexRef<IndexType, Output: RefMut> with () {
    fn index_ref_mut(&mut self, index: IndexType) -> &mut Self::Output;
}
```

`IndexValue`'s `Output: Copyable` says what its unmarked `type Output` says
today: it hands out a copy, so the element must not be affine. `IndexAssign`
leaves `Output` as `Index` declares it. `IndexRef` and `IndexRefMut` add a
bound and keep the declared affinity, so `List<affine T>` still lends an affine
element by reference.

`IndexRefMut` sits under `IndexRef` because every element that can be lent by
`&mut` can be lent by `&`. `RefMut: Ref` makes the narrowing consistent.
`IndexValue` and `IndexAssign` get no such order. A container may serve reads
without writes (`Slice`), and an affine element may be lent by reference but
never copied out.

`IndexSwap` names no element type, so it stays independent of `Index`.

A container then declares its element type once per key, and the four traits
cannot disagree on it, since there is one `Output` to disagree about:

```wado
impl<affine T> Index<i32> for List<T> {
    type Output = T;
}
```

The rule the specification states as "an impl whose `Output` differs from
another's is a compile error" becomes the supertrait obligation, and
`enforce_index_outputs_agree` is deleted. A bound pins `Output` through any of
the subtraits, as `C: IndexValue<i32, Output = u8>` does today. Pinning a
supertrait's associated type through a subtrait already compiles.

### A projection always names its trait's arguments

An associated type bound is read at the arguments its trait is reached at, so
every projection must know them. Two forms of bound left them unknown, and both
are errors.

A bound that writes no argument for a parameter without a default, `H: Holder`,
named no instantiation of `Holder`. It held wherever any impl did, and a
projection off it compared equal to the projection at every argument list, so
a type implementing the trait twice could have one impl's answer stand for the
other's.

A bound whose argument projects through itself, `T: Conv<T::Out>`, names a type
defined by itself, and so do two bounds projecting through each other,
`T: A<T::X> + B<T::Y>` or `T: A<U::X>, U: B<T::Y>`. Rust rejects each as a cycle. `T: Conv<O, Out = O>`
says the same with a parameter of its own.

Neither form appeared outside the compiler's own fixtures, so the refusal costs
no program its expressiveness. The one thing the first form said that nothing
replaces is "some `Holder`, whichever": `T: Holder<K>, K` asks the caller to
settle `K`, which a type implementing `Holder` twice leaves to a turbofish.

## Roadmap

- [x] Associated type bounds: parsed, checked at the impl that answers the bound,
  and implied in each of the three positions. Done when e2e fixtures state each
  position, an impl that fails the bound, and a body that relies on the implied
  bound. The rule is in `docs/spec-traits.md`.
- [ ] A parameter a pin names has the associated type's bounds. Done when e2e
  fixtures state a body relying on a bound the trait declares and on one a bound
  asks, through a method call and through a call that owes the bound, and the
  note in `docs/spec-traits.md` names only a type built over a parameter.
- [ ] A type built over a parameter has them too. Done when the same fixtures
  exist for `Item = List<A>`, one of them with an impl for `List<T>` that asks
  more of `T`, and the note is gone.
