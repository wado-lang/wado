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

### Affinity in an associated type bound

An associated type bound reads the `affine` mark as a type parameter and an
associated type declaration read it. An unmarked bound, `Trait<Assoc: A>`,
requires `Assoc` to be not affine. A marked one, `Trait<affine Assoc: A>`,
admits an affine `Assoc`. One rule then holds wherever a type is introduced or
bounded: unmarked is not affine, and `affine` is affine or not.

A bound that leaves `Assoc` out narrows nothing, so `Assoc` keeps what its
declaration says.

The cost is a mark on every bound that names an associated type declared
affine, which a bound that only wants `A` writes as well. That is the trade
taken: a reader learns one reading of the mark rather than a different one per
position. Forgetting the mark is not silent either: the bound then requires a
type that is not affine, and an impl binding an affine one is a compile error
at that impl.

`Copyable` stays `internal`. Under this rule an unmarked position already says
"not affine", so a public `Copyable` would be a second way to write it, and a
writer would have to choose between the two.

### The indexing traits on one element type

A trait `Index<I>` names the element type a container holds at key `I`, and
nothing else. The four traits that read or write the element are its subtraits,
and each bounds `Output` by what its access needs:

```wado
pub affine trait Index<IndexType> with () {
    affine type Output;
}
pub affine trait IndexAssign<IndexType>: Index<IndexType> with () {
    fn index_assign(&mut self, index: IndexType, value: Self::Output);
}
pub affine trait IndexRef<IndexType>: Index<IndexType, affine Output: Ref> with () {
    fn index_ref(&self, index: IndexType) -> &Self::Output;
}
pub affine trait IndexRefMut<IndexType>: IndexRef<IndexType, affine Output: RefMut> with () {
    fn index_ref_mut(&mut self, index: IndexType) -> &mut Self::Output;
}
```

`IndexAssign` leaves `Output` as `Index` declares it. `IndexRef` and
`IndexRefMut` add a bound, and write `affine` to keep an affine element, since
`List<affine T>` lends one by reference.

`IndexValue` narrows `Output` to not affine and adds no trait. That keeps what
its unmarked `type Output` says today: it hands out a copy, so the element must
not be affine. How a bound names an associated type without naming a trait is
not settled; see Known gaps.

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

## Roadmap

1. Associated type bounds: parsed, checked at the impl that answers the bound,
   and implied in each of the three positions, with the `affine` mark read as
   above. Done when e2e fixtures state each position, an impl that fails the
   bound, an unmarked bound refusing an affine type, and a body that relies on
   the implied bound. The rule moves into `docs/spec-traits.md`, and the reading
   of `affine` into `docs/spec-affine.md`.
2. `Index<I>` in `core:prelude`, with `IndexAssign`, `IndexRef` and
   `IndexRefMut` as its subtraits, and an `Index` impl for each container and
   key: `List`, `Array`, `Slice`, `HashMap`, `TreeMap`, and `package-loam`'s
   `Values`. `IndexValue` joins once the first known gap is closed. Done when
   `enforce_index_outputs_agree` checks nothing the supertrait obligation
   answers, its fixtures for those traits report the obligation instead, and
   `docs/spec-standard-traits.md` states the traits as above in place of the
   independence sentence.

## Known gaps

- A bound has no spelling that names an associated type with no trait, so it
  cannot narrow an affine one to not affine alone. `Trait<Assoc>` already reads
  as a positional argument naming a type `Assoc`. `IndexValue`'s supertrait
  clause needs that narrowing, so until it is spelled `IndexValue` keeps its own
  unmarked `type Output`, and the rule that its `Output` agrees with the other
  traits' stays a separate check for it.
- A newtype inherits its base's indexing impls. How a newtype's own `IndexRef`
  meets its `Index` obligation, through its own `Index` impl or through the one
  it inherits, is not settled.
