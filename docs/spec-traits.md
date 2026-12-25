# Traits

A trait names methods that types implement. A type parameter bounded by a
trait offers those methods, a call reaches the one impl that answers it, and
coherence decides where an impl may be written. Some impls the compiler
derives. The traits the prelude declares are in
[Standard Traits](./spec-standard-traits.md).

## Declaring and Implementing Traits

Trait methods use static dispatch: every call is resolved at compile time.

A `trait` and an `interface` are declared in the type namespace: one name reaches one declaration wherever it is written. Neither denotes a type. Each names a set of operations, and no value has one as its type, so a type position naming one is a compile error. A trait reaches a type only as a bound (`fn f<T: Greet>(x: T)`).

<!-- {"fixture":"spec_traits_greet.wado"} -->

```wado
// Trait declaration
trait Greet {
    fn greet(&self) -> String;
}

// Trait implementation
struct Person {
    name: String,
}

impl Greet for Person {
    fn greet(&self) -> String {
        return `Hello, ${self.name}!`;
    }
}

// Usage
test {
    let p = Person { name: "Alice" };
    assert p.greet() == "Hello, Alice!";
}
```

An impl, with a trait or without one, is written for a type or for one
reference to it (`impl Greet for &Person`, `impl &mut Person`). A reference to
a reference (`&&Person`, `&mut &Person`) is a compile error there.

An impl method takes and returns what its trait method declares, read at the
impl. Its own type parameters require no more than the trait method's do: each
bound the impl writes must follow from the trait's bounds on that parameter,
directly or through a supertrait. A caller through the trait passes what the
trait's bounds admit, so `fn call<T: Ord>` cannot implement `fn call<T: Eq>`,
while `fn call<T: Eq>` implements `fn call<T: Ord>`, and so does `fn call<T>`.

### Supertraits

A trait can require its implementors to implement other traits. `impl Ord for T`
then fails unless `T` also implements `Eq`, and `T: Ord` alone is enough to use
`Eq`'s methods:

<!-- {"fixture":"spec_traits_supertraits.wado"} -->

```wado
trait Ord: Eq {
    fn cmp(&self, other: &Self) -> Ordering;
}

trait Circle: Shape + Display {
    fn radius(&self) -> i32;
}

// `T: Ord` implies `T: Eq`
fn dedup_sorted<T: Ord>(items: List<T>) -> List<T> {
    let mut out: List<T> = [];
    for let x of items {
        if out.is_empty() || out[out.len() - 1] != x { out.push(x); }
    }
    return out;
}

test {
    assert dedup_sorted([Id { n: 1 }, Id { n: 1 }, Id { n: 2 }]).len() == 2;
}
```

A trait that reaches itself through supertraits is an error. A method name
reachable through more than one of a receiver's bounds is ambiguous at the call
site; name the trait that declares it to resolve it (`Left::name(&x)`, a
[qualified call](#qualified-calls)). The bounds a body may name that way include
the implied ones, so `Eq::eq(&a, &b)` resolves under `T: Ord`.

### Multiple Traits

A struct can implement multiple traits:

<!-- {"fixture":"spec_traits_multiple.wado"} -->

```wado
trait Named {
    fn name(&self) -> String;
}

trait Aged {
    fn age(&self) -> i32;
}

impl Named for Person {
    fn name(&self) -> String { return self.name; }
}

impl Aged for Person {
    fn age(&self) -> i32 { return self.age; }
}

test {
    let p = Person { name: "Alice", age: 30 };
    assert p.name() == "Alice" && p.age() == 30;
}
```

### Method Resolution

A call `recv.m(args)` resolves in one order. The receiver decides which step
answers:

1. An inherent method (`impl Type { … }`) shadows the trait methods of that
   name at its link of the newtype chain and at every link past it. A trait
   impl at a nearer link answers instead.
2. A reference receiver's concrete `&T` impls come before its pointee's.
3. The trait impls that apply to the receiver are ranked, below.
4. A receiver whose type is a type parameter answers from its bounds instead.
   A method that two or more of them declare is an error.

A link is one type of the newtype chain together with the references to it. A
call on `&W`, where `W` is a newtype over `Inner`, has two links: `&W` and `W`,
then `&Inner` and `Inner`. So an inherent `fn m(&self)` on `W` shadows an
`impl Tr for &W` as well as an `impl Tr for W`, and a trait impl on `W` answers
before an inherent method on `Inner`.

<!-- {"fixture":"spec_traits_inherent_wins.wado"} -->

```wado
struct Robot { id: i32 }

// Inherent method
impl Robot {
    fn greet(&self) -> String { return "Beep boop"; }
}

// Trait method (won't be called because inherent method exists)
impl Greet for Robot {
    fn greet(&self) -> String { return "Hello from trait"; }
}

test {
    let r = Robot { id: 1 };
    assert r.greet() == "Beep boop";  // inherent method wins
}
```

A call in a generic body is selected again at each instance. The body is
checked against the impl selected in the generic body itself, and an instance
with an impl written for it takes that impl instead. This holds for a method
call and a static call alike.

The two impls must agree on the signature the body was checked at. Where the
written impl binds an associated type differently, its method takes or returns
other types than the body passes or expects, and that instance is an error.

#### Scope

A trait contributes candidates only where its declaration is in scope: declared
in this module, imported by name or alias, or re-exported to it through
`pub use`. The prelude's traits are the only ones in scope everywhere. Importing
a type brings none of the traits its impls mention. A bound is a name like any
other, so calling a supertrait's method through `T: Sub` needs `Base` imported
too. This is what keeps a library's new blanket impl from changing what a call
means in a module that never named it.

An impl is visible everywhere, so one in a module the caller never named still
answers once its trait is in scope. Two same-named traits declared in different
modules are distinct traits: each module's call reaches the one it imported, and
a module importing both has the two-trait ambiguity below.

A call whose only candidates come from traits out of scope is an error that
names the trait to import. Here the module imports `Speaker`, whose `shout`
comes from an impl of `Loud`, and not `Loud` itself:

<!-- {"fixture":"trait_error_unimported_trait_method.wado"} -->

```wado
use { Speaker } from "./sub/trait_scope_lib.wado";

export fn run() {
    let s = Speaker { id: 3 };
    // error: 'Loud' is not imported here: 'Speaker' has 'shout' through it;
    // import the trait to call it
    assert s.shout() == "speaker:3";
}
```

#### Candidates

A call's candidates come from two places:

- The impls whose target reaches the receiver anywhere along its newtype chain:
  one written for the receiver's own type, for one instantiation of it
  (`impl Tag for Box<i32>`), for some of its instantiations
  (`impl<T> Tag for Pair<T, i32>`), or for its head (`impl<T> Tag for Box<T>`).
- Every value blanket (`impl<T: Bound> Tr for T`) whose bounds the receiver
  satisfies.
- Every reference blanket (`impl<T: Bound> Tr for &T`) whose bounds the pointee
  of a reference receiver satisfies.

A target reaches a receiver when every position it pins holds the receiver's
argument there. A type parameter stands for one type wherever the target writes
it, at any depth. So `impl<T> Tag for Pair<List<T>, i32>` reaches
`Pair<List<u8>, i32>`, and `impl<T> Tag for Pair<T, T>` does not reach
`Pair<i32, i64>`.

A value blanket must bound its receiver parameter. An unbounded
`impl<T> Tr for T` names no condition that could select it, so it is rejected
where it is written.

`()` is the unit type, not the empty tuple `[]`, so an impl for `[..T]` never
reaches it. An anonymous struct is a shape no impl can name, so only a value
blanket reaches it.

#### The Order

Several impls applying to one receiver is normal: a trait carries several
blanket impls. They are ranked:

1. A variadic impl (`impl<..T> Tr for [..T]`) yields to a non-variadic one of
   the same trait at the same argument list.
2. The newtype before its base. The search stops at the first level of the
   receiver's newtype chain that answers.
3. Within one level, the impl that names more of the receiver, among the impls
   of one trait. Impls of two traits at one level are the ambiguity below,
   however much of the receiver each names. One written for the receiver
   (`impl Tag for Box<i32>`) comes first, then one written for its head
   (`impl<T> Tag for Box<T>`), then a value blanket
   (`impl<T: Bound> Tr for T`). A blanket names no type at all, only a
   condition the receiver meets. At one argument list, an impl writing the
   trait's arguments (`impl Pick<String> for Tag`) comes before one writing a
   parameter there (`impl<K> Pick<K> for Tag`). See
   [Specific Impls Win](#specific-impls-win).

A candidate's level is the level it is selected at. An impl whose target is the
newtype sits at the newtype's level and one targeting the base at the base's. A
blanket sits at the level where its bounds hold. A newtype inherits its base's
impls, so a blanket whose bound only the base satisfies is still a candidate for
the newtype, at the base's level. This holds when the bound is met through
another blanket too: if that blanket's own bound holds only at the base, both
sit at the base's level.

A reference does not interrupt the chain. A call on `&W`, where `W` is a newtype
over `Inner`, visits `&W`, then `W`, then `&Inner`, then `Inner`. Within one
level the reference precedes its pointee.

A reference blanket's method taking `&self` or `&mut self` is the exception. The
pointee's own method of that name answers first, and the blanket's where the
pointee has none. Both would read the same value, and the pointee's reads it
directly. So a reference blanket forwards to its pointee with
`(*self).method()`. Its method taking `self` by value keeps the order: it takes
the reference, where the pointee's would take the value out of it.

A newtype over a reference continues to the pointee. A call on `H`, where
`type H = &mut T`, visits `H`, then `&mut T`, then `T`, so `T`'s impls answer it
as they answer a call on `&mut T`. Only a reference a newtype wraps continues
the chain this way. See
[A Newtype over a Reference](./spec-types.md#a-newtype-over-a-reference).

How many positions a head impl pins is not part of its generality, so
`impl<T> Tr for Pair<T, i32>` and `impl<A, B> Tr for Pair<A, B>` tie at
`Pair<String, i32>`.

Where an impl was written is read at no rank, so a call means the same thing to
every reader. Specificity is not a rank either: generality reads an impl's
target, never its bounds, so `impl<T: A + B>` beside `impl<T: A>`, or
`impl<T: Ord>` beside `impl<T: Eq>`, reports rather than preferring the narrower
one.

#### Ambiguity

Candidates the ranks cannot separate are an error, reported at the call. There
are three shapes, because the fix differs:

- Two traits declaring the method name at one level. They share no contract,
  so the call names one: `Alpha::describe(&x)`. An impl written for the
  receiver does not outrank another trait's head impl or blanket: ranking them
  would let a library's new impl change what the call means. Blankets of two
  traits join this collision like any other candidate.
- Two blankets of one trait, the receiver satisfying both bounds. A blanket has
  no name to call it by, so the fix is an `impl Tr for TheType`, which
  generality puts above both.
- Two head impls of one trait that both reach the receiver. Neither can be named
  at the call either, and the fix is the same.

The second shape, where `Point` implements `Limit` and, as a struct, satisfies
`ReflectStruct`:

<!-- {"fixture":"error_ambiguous_value_blankets.wado"} -->

```wado
impl<T: Limit> Describe for T {
    fn describe(&self) -> String {
        return `limit:${T::limit()}`;
    }
}

impl<T: ReflectStruct> Describe for T {
    fn describe(&self) -> String {
        return `struct:${Reflect::<T>::decl_name()}`;
    }
}

struct Point {
    x: i32,
}

impl Limit for Point {
    fn limit() -> i32 {
        return 7;
    }
}

export fn run() {
    let p = Point { x: 1 };
    // error: ambiguous blanket impls of 'Describe' for 'Point': 'T: Limit' and
    // 'T: ReflectStruct' apply, and nothing ranks them; write
    // 'impl Describe for Point'
    assert p.describe() == "limit:7";
}
```

Overlapping blankets are not rejected where they are written. Whether two bounds
can both hold is not decidable there, since another module may implement either
bound for a new type at any time. So overriding a library's blanket with a
second blanket of your own reports at every type satisfying both bounds. Write
`impl Tr for YourType` instead.

Arguments filter candidates before the ranks run: one trait at several argument
lists is an overload set the call's arguments choose from (see
[One Trait at Two Argument Lists](#one-trait-at-two-argument-lists)). Blankets
of one trait at several argument lists are an overload set too, where no impl
for the type itself answers.

#### Eligibility

A bound that does not hold produces no candidate. An impl's bound on its own
parameter is read the same way wherever the impl puts that parameter: in a type
argument (`impl<T: B> Tr for List<T>`), in a pointee (`impl<T: B> Tr for &T`),
or in a pack's elements (`impl<..T: B> Tr for [..T]`).

A rigid type parameter satisfies a bound from the bounds in force on it and from
nothing else. So `[..T]: Ord` does not hold of `[A, B]` under
`A: Inspect, B: Inspect`, and the body that wants it writes `A: Ord, B: Ord`.

A blanket's receiver parameter is matched by position, not by spelling: a method
parameter named `T` inside the method is the method's own `T`.

#### Qualified Calls

Wado has no fully qualified `<Type as Trait>::method()` form. A call names its
trait with the trait-qualified form `Trait::method(recv, args…)` instead:

<!-- {"fixture":"spec_traits_qualified_calls.wado"} -->

```wado
fn show(p: P, f: &mut Formatter) {
    Display::fmt(&p, f);          // p implements two traits declaring `fmt`
}

fn name_of<T: Left + Right>(x: T) -> String {
    return Base::name(&x);        // supertrait diamond inside a generic body
}

test {
    let f = true;
    assert Take::<B>::take(&f, B { v: 1 }) == 10; // one trait's argument list, pinned
    let mut buf = "";
    show(P { v: 1 }, &mut Formatter::new(&mut buf));
    assert buf == "display" && name_of(P { v: 2 }) == "base";
}
```

The receiver is the first argument, spelled to match the method's `self` mode:
`&x` for `&self`, `&mut x` for `&mut self`, the value for `self`. A mismatched
mode is an error, not a coercion, since a value passed to a `&mut self` method
would mutate a copy and drop the change. The one exception is the language's one
reference coercion: `&mut x` also answers a `&self` method. Trailing default
arguments may be omitted, as in the method form.

The receiver supplies `Self`, so a turbofish on the trait carries only the
trait's own arguments. It pins one argument list of an overload set. Without
one, the call's arguments select within the named trait as a method call's do.

Only the named declaration answers. An auto-derived `Eq` answers `Eq::eq`, never
a user trait that happens to declare `eq`. In a generic body the named trait must
be among the receiver's bounds, implied ones included, and a same-named trait of
another module does not answer for it.

A qualified call selects the impl the method form would:
`IntoIterator::into_iter(&list)` takes `impl IntoIterator for &List<T>`, as
`(&list).into_iter()` does.

`Type::method(…)` names what the type answers `method` with, whichever kind it
is, in the order above: the nearest link of the type's chain, and there the
type's own declaration before a trait's. Two traits answering at one link are
ambiguous, whether each declares a static or a method. As for a method call, a
trait the call site has not imported answers only where nothing else does.
Where a method answers, `Type::method(recv, args…)` selects what
`recv.method(args…)` selects, and `recv` must be of that type or a resource
extending it. A trait's method that the spelling does not reach is reached as
`Trait::method(recv, …)`.

A type argument the spelling omits is an inference variable, so
`Pair::method(…)` means `Pair::<_, _>::method(…)`. A call holding an inference
variable, this one or a method call on a receiver whose type holds one,
resolves exactly as the spelling with every argument would at the instance
inference settles. The order runs at the type as it stands, and an impl takes
part while some instance of the variables could let it apply.

Where every impl left takes a receiver, the call selects what `recv.method(…)`
selects, and the receiver's type settles the variables. Where every one is a
static, the expected type or an argument settles them, as a generic function's
parameters are settled. Where impls of both kinds are left, the call cannot
tell whether its first argument is a receiver, and names the trait or the
type's arguments to say. Where several impls are left and the call must be
resolved before inference settles them, it asks for a turbofish or an
annotation; where none is, the method does not exist at any instance.

The impl a call resolves to settles none of the variables its receiver's type
holds. A variable nothing else settles is reported as one that cannot be
inferred, even where only one impl could apply: inferring it from that impl
would let an impl written for another type later make the call fail. A bound on
a settled subject is another question, which only that subject's own impls
answer ([Bounds on Generic Traits](#bounds-on-generic-traits)).

A numeric literal's variable is the exception. Where one impl alone could
answer a method on a receiver holding it, that impl settles it:
`wrap(1).tag()` under `impl Tag for Bx<u64>` takes `1` as `u64`. The literal's
type is a default that settles last, and the impl only chooses it earlier.

> Not yet implemented: only selecting the method a call names reads a type
> holding a variable as open. Every other question, a bound check among them,
> reads it as a type that holds only what every type holds, so a call can be
> refused before inference settles a variable that would let it apply. See
> [WEP: Omitted Type Arguments Are Inference Variables](./wep-2026-11-19-omitted-type-arguments.md).

An associated function with no `self` has no receiver argument to bind `Self`
from, so the trait's turbofish binds it: `Trait::<Self = T>::method(…)`. The
binding closes the list, after the trait's own arguments
(`Conv::<i32, Self = S>::make()`), and only the impls of the trait at those
arguments answer. A receiver-taking method takes the binding too, and its
receiver must then be of the bound type. The binding names the receiver of a
call, so the path is always called, and only a trait's turbofish takes one.

<!-- {"fixture": "trait_self_binding.wado"} -->

```wado
assert Conv::<i32, Self = S>::make() == 1;
assert Conv::<String, Self = S>::make() == "one";
```

A `_` may stand for one of the trait's arguments. A call argument settles it
where the trait declares that parameter with it. Under
`trait Conv<A> { fn from_one(a: A); }`, `Conv::<_, Self = S>::from_one("a")`
reads the `_` as `String`. A `_` nothing in the call settles is an error, even
where a single impl applies.

> Not yet implemented: binding `Self` to a type parameter in scope for a method
> with no `self`. `Tag::<Self = T>::tag()` in the body of `fn f<T: Tag>()` is
> reported as an unknown function. `T::tag()` calls it.

A reflection trait's one type argument is its subject, with no binding
([Trait-Qualified Calls](./spec-reflection.md#trait-qualified-calls)).

Rationale: [WEP: Trait Resolution — One Order, Written Down](./wep-2026-09-01-trait-resolution.md),
[WEP: Omitted Type Arguments Are Inference Variables](./wep-2026-11-19-omitted-type-arguments.md).

### Default Method Implementations

Trait methods can have default implementations. Implementors can override them or use the defaults:

<!-- {"fixture":"spec_traits_default_methods.wado"} -->

```wado
trait Summary {
    fn title(&self) -> String;  // required - must be provided

    // Default method - uses self.title()
    fn summary(&self) -> String {
        return `Title: ${self.title()}`;
    }
}

struct Article { headline: String }

// Only provides the required method; summary() uses the default
impl Summary for Article {
    fn title(&self) -> String { return self.headline; }
}

struct Report { headline: String, body: String }

// Overrides the default summary()
impl Summary for Report {
    fn title(&self) -> String { return self.headline; }
    fn summary(&self) -> String { return `${self.headline}: ${self.body}`; }
}

test {
    assert Article { headline: "Rain" }.summary() == "Title: Rain";
    assert Report { headline: "Rain", body: "wet" }.summary() == "Rain: wet";
}
```

Default methods can call other trait methods (both required and default), and the calls are resolved against the implementing type.

A default body is checked once, against the trait rather than any implementor.
It sees `Self` only through the trait and its supertraits, so a method that
every implementor happens to declare on its own is out of its reach.

### Associated Types

Traits can declare associated types: placeholder types that implementors specify:

<!-- {"fixture":"spec_traits_assoc_types.wado"} -->

```wado
trait Container {
    type Item;  // Associated type declaration

    fn get(&self) -> Self::Item;
    fn set(&mut self, value: Self::Item);
}

struct IntBox {
    value: i32,
}

impl Container for IntBox {
    type Item = i32;  // Associated type binding

    fn get(&self) -> Self::Item {
        return self.value;
    }

    fn set(&mut self, value: Self::Item) {
        self.value = value;
    }
}

test {
    let mut b = IntBox { value: 1 };
    b.set(42);
    assert b.get() == 42;
}
```

Within trait methods and implementations, `Self::TypeName` refers to the associated type. The type is resolved at compile time based on the implementing type.

An impl's header cannot name an associated type the impl itself binds, as in
`impl Conv<Self::Item> for X`: the type is bound at the very arguments the
header writes. One that another trait binds for the target may be named there.

### Bounded Associated Types

Associated types can have trait bounds that constrain what types can be used as the associated type:

<!-- {"fixture":"spec_traits_bounded_assoc.wado"} -->

```wado
trait Collection {
    type Element;
    type Builder: CollectionBuilder<Element = Self::Element, Output = Self>;
}

// A generic body relies on the bound: the builder builds a `C`
fn build_one<C: Collection>(b: C::Builder, e: C::Element) -> C {
    let mut b = b;
    b.add(e);
    return b.build();
}

test {
    assert build_one::<Bag>(BagBuilder { items: [] }, 7).items == [7];
}
```

Here `Builder` must implement `CollectionBuilder` with matching `Element` and `Output` types. The `Type = ConcreteType` syntax constrains associated types of the bound trait to specific types.

### Generic Associated Types

An associated type may declare type parameters of its own. It then names a
family of types, one for each list of arguments. A projection supplies the
arguments: `S::Buf<i32>` and `Self::Buf<E>`.

<!-- {"fixture":"generic_assoc_type.wado","assert":false} -->

```wado
trait Store with () {
    type Buf<E>;

    fn filled<E>(&self, n: i32, value: E) -> Self::Buf<E>;
    fn count<E>(&self, buf: &Self::Buf<E>) -> i32;
}

struct Lists {}

impl Store for Lists {
    type Buf<E> = List<E>;

    fn filled<E>(&self, n: i32, value: E) -> List<E> {
        return List::<E>::filled(n, value);
    }

    fn count<E>(&self, buf: &List<E>) -> i32 {
        return buf.len();
    }
}
```

A projection writes as many arguments as the associated type declares, so
`S::Buf` alone names no type. Two projections of one associated type off one
type parameter are one type exactly when their arguments are, so a call infers
`E` from `S::Buf<i32>`:

<!-- {"fixture":"generic_assoc_type.wado"} -->

```wado
fn both<S: Store>(s: &S) -> [S::Buf<i32>, S::Buf<String>] {
    return [s.filled(2, 7), s.filled(3, "x")];
}

fn total<S: Store>(s: &S) -> i32 {
    let [ints, strs] = both(s);
    return s.count(&ints) + s.count(&strs);
}

test "a projection's arguments pick the member of the family" {
    let l = Lists {};
    let [ints, strs] = both(&l);
    assert ints == [7, 7] as List<i32>;
    assert strs == ["x", "x", "x"] as List<String>;
}
```

An impl binds the family with the parameters the trait declares: as many, and
each with the bounds the trait gives the parameter at that position. The names
are the impl's own. A bound cannot bind a family (`S: Store<Buf = X>`), since
it is no single type until a projection gives it arguments. Each parameter is a
plain type parameter. A pack, an effect parameter, or a default is an error,
since a projection writes one type per parameter.

A bound on a parameter (`type Buf<E: Elem>`) is in scope in the impl's binding,
and every projection's argument must satisfy it. A bound on the associated type
itself (`type Buf<E: Elem>: Len`) holds of every member of the family. The
impl's binding must satisfy it under the parameter bounds alone, and a generic
body relies on it:

<!-- {"fixture":"generic_assoc_type_bounds.wado"} -->

```wado
trait Store with () {
    type Buf<E: Elem>: Len;

    fn hold<E: Elem>(&self, items: List<E>) -> Self::Buf<E>;
}

struct Weigher {}

impl Store for Weigher {
    type Buf<E: Elem> = Weighed<E>;

    fn hold<E: Elem>(&self, items: List<E>) -> Weighed<E> {
        return Weighed { items };
    }
}

fn measure<S: Store, E: Elem>(s: &S, items: List<E>) -> i32 {
    let held: S::Buf<E> = s.hold(items);
    return held.len();
}

test "the type's own bound answers for each member of the family" {
    assert measure(&Weigher {}, [3, 4] as List<i32>) == 7;
}
```

Both kinds of bound are written in the trait, so a trait parameter in one
means the argument the trait is reached at. Under `S: Store<i32>`,
`type Buf<E: Conv<X>>` owes `E: Conv<i32>`. Under `H: Holder<i32>`,
`type Out: Into<X>` gives `H::Out` the methods of `Into<i32>`. A projection of
`Holder<i32>`'s `Out` and one of `Holder<String>`'s are two types.

A trait reference writes an argument for every parameter that has no default,
so `H: Holder` is an error where `Holder`'s parameter has none. This holds for
a parameter after a pack too: under `trait Foo<..P, K>`, `T: Foo` writes no
`K`. A projection therefore always names the arguments its trait is reached at.
Inside a trait, `Self` reaches it at its own parameters: in
`trait Derived<P>: Base<P>`, an `Item` that only `Base` declares is `Base<P>`'s
as `Self::Item`.

A trait's parameter after its pack takes no default. A trait reference writes
the pack's arguments flat, so under `trait Foo<..P, A, B = i32>` nothing would
say whether the last argument written is `B`. A default ahead of the pack
(`trait Top<A = i32, ..P>`) is read from the left and is legal. So is one after
the pack of a type or a function, whose pack can be written as one tuple, which
says where the pack ends.

A bound's argument cannot project back through that bound. In `T: Conv<T::Out>`,
where `Conv` declares `Out`, `T::Out` would be `Conv`'s `Out` at the very
argument it is written in: a type defined by itself. Two bounds projecting
through each other do the same: in `T: A<T::X> + B<T::Y>`, where `B` declares
`X` and `A` declares `Y`, each projection is read at the other. Bounds on two
parameters are no different: `T: A<U::X>, U: B<T::Y>`. The same holds for
supertraits, which bound `Self`, unless the trait declares the name itself:
`Self::Out` is then its own `Out`. A parameter of its own names the type
instead: `T: Conv<O, Out = O>`.

### Blanket Implementations

A blanket impl provides a trait implementation for all types that satisfy a given bound:

<!-- {"fixture":"spec_traits_blanket_impl.wado"} -->

```wado
// Any type that builds itself satisfies Collection automatically
impl<T: CollectionBuilder<Output = T>> Collection for T {
    type Element = T::Element;
    type Builder = T;
}

fn element<C: Collection>(e: C::Element) -> C::Element { return e; }

test {
    assert element::<Bag>(7) == 7;  // `Bag`'s `Element`, through the blanket
}
```

This avoids the need for explicit `impl Collection for ...` on every self-building type. `T::Element` names the `Element` that `T`'s `CollectionBuilder` impl binds.

### Impl Type Parameters Are Declared

An `impl` declares its type parameters in `impl<...>`, and that list is the only way to introduce one. A name in the target or the trait reference that the list does not hold is a type, and the module must declare it:

<!-- {"fixture":"spec_traits_impl_params.wado"} -->

```wado
impl<T> Stack<T> {                    // inherent
    fn size(&self) -> i32 { return self.items.len(); }
}
impl<T: Ord> Stack<T> {               // with a bound
    fn is_sorted(&self) -> bool { return self.items == self.items.sorted(); }
}
impl<K: Ord, V> Table<K, V> {         // every parameter listed
    fn len(&self) -> i32 { return self.keys.len(); }
}
impl<T> Default for Stack<T> {        // trait implementation
    fn default() -> Stack<T> { return Stack { items: [] }; }
}
impl Display for Stack<i32> {         // one instantiation declares none
    fn fmt(&self, f: &mut Formatter) { f.write_str(`${self.items.len()} ints`); }
}

test {
    let s = Stack { items: [1, 2] };
    assert s.size() == 2 && s.is_sorted() && `${s}` == "2 ints";
    assert Stack::<String>::default().size() == 0;
    assert Table { keys: [1], values: ["one"] }.len() == 1;
}
```

### Impl Type Parameters Must Be Determined

An `impl`'s target and trait reference between them must name every type parameter it declares. A use site determines them from the receiver and the trait arguments and from nothing else, so one neither mentions has no value to be given:

<!-- {"fixture":"spec_traits_impl_param_undetermined.wado"} -->

```wado
impl<A: Eq, T: Eq> Dup for T {  // ERROR: the type parameter `A` is not
                                //        constrained by the impl target
                                //        or the trait reference
    fn dup(&self) -> bool { return true; }
}
```

A bound determines one too, through the types it writes:

<!-- {"fixture":"spec_traits_impl_param_by_bound.wado"} -->

```wado
// `S` fixes `FieldTypes`, which fixes `..F`
impl<S: ReflectStruct<FieldTypes = [..F]>, ..F: Inspect> Show for S {
    fn show(&self) -> String {
        let mut out = "";
        for let f of ReflectStruct::<S>::members() {
            out.push_str(`${f.get(self):?};`);
        }
        return out;
    }
}

test {
    assert Point { x: 1, y: 2 }.show() == "1;2;";
}
```

The bound's subject is not itself determined this way: `A: Eq` says what `A` must satisfy, not what `A` is.

A call that names no trait arguments leaves a parameter only the trait reference names to inference, as it leaves a generic function's. A bound that reads it settles it where it can ([Bounds on Generic Traits](#bounds-on-generic-traits)), and the expected type or a later use does otherwise. The bound is checked at the type the parameter settles to, and a parameter nothing settles is an error.

<!-- {"fixture":"spec_traits_impl_param_by_call.wado"} -->

```wado
impl<A, T: Source<A>> Tag<A> for T {
    fn tag(&self) -> A { return self.first(); }
}

test {
    let two = Two { n: 7 };
    let n: i32 = two.tag();          // `A` is `i32`, so `Two: Source<i32>`
    let s: String = Tag::tag(&two);  // `A` is `String`
    assert n == 7 && s == "7";
    assert Tag::<i32>::tag(&two) == 7;

    let one = One { n: 7 };
    let v = one.tag();               // `One` has `Source<i32>` alone
    assert `${v}` == "7";
}
```

### Trait Arguments Meet the Trait's Parameter Bounds

A trait reference's arguments must meet the bounds the trait puts on its parameters, with `Self` standing for the implementing or bounded type. This holds of an `impl` header and of a bound alike. As in Rust, nothing implies those bounds onto the arguments: an impl parameter has only the bounds the impl writes, so it restates what the trait needs.

<!-- {"fixture":"impl_trait_arg_unmet_param_bound_error.wado"} -->

```wado
trait Q with () {
    type QOut;
    fn q() -> i32;
}

trait P with () {}

trait Tr<T: Q> with () {
    fn run(&self) -> i32;
}

struct X {}

impl<U: P> Tr<U> for X {  // ERROR: type 'U' does not implement trait 'Q'
    fn run(&self) -> i32 {
        return 1;
    }
}
```

### Trait Bounds

Type parameters can have trait bounds that constrain what types can be used:

<!-- {"fixture":"spec_traits_bounds.wado"} -->

```wado
// Struct with trait bound
struct SortedPair<T: Ord> {
    first: T,
    second: T,
}

// Multiple bounds with + syntax
struct PrintableOrd<T: Ord + Printable> {
    value: T,
}

// Bounds on function type parameters
fn max<T: Ord>(a: T, b: T) -> T {
    if a > b { return a; }
    return b;
}

// Bounded impl blocks - methods only available when T: Ord
impl<T: Ord> Pair<T> {
    pub fn sort(&mut self) { *self = self.sorted(); }
    pub fn sorted(&self) -> Pair<T> {
        return if self.first > self.second { Pair { first: self.second, second: self.first } } else { *self };
    }
}

// Bounded trait implementations - Pair<T> implements Eq only when T: Eq
impl<T: Eq> Eq for Pair<T> {
    fn eq(&self, other: &Self) -> bool {
        return self.first == other.first && self.second == other.second;
    }
}

test {
    assert max(3, 7) == 7;
    assert SortedPair { first: 1, second: 2 }.second == 2;
    assert PrintableOrd { value: 5 }.value.print() == "5";
    let mut p = Pair { first: 2, second: 1 };
    p.sort();
    assert p == Pair { first: 1, second: 2 };
}
```

A type parameter has no fields. A field read on one is an error where it is
written, and so is one on `Self` in a trait or on an associated type, whatever
type a use supplies.

### A Reference as a Type Argument

A reference satisfies a bound in one of two ways. A trait implemented for the
reference is satisfied by that impl. Otherwise the reference stands in for what
it points to: `&T` satisfies a bound `T` satisfies, and a method called through
the bound is the referent's, called through the reference. An associated type
read through the bound is the answering impl's, as the method is.

It stands in only where every method borrows it. A reference does not satisfy
through its referent:

- a trait with a method taking `self` by value, which would read the referent
  out of the reference;
- a trait with a method that has no receiver and names `Self`, which has
  nothing to read through;
- a trait with a method that names `Self` past its receiver, other than to
  project an associated type off it: the referent's method takes and gives the
  referent where the bound says the reference;
- `Ord`.

Such a trait is satisfied by the value, or by a reference it is implemented
for, as [`Iterator` is for `&mut I`](./spec-standard-traits.md#iterator---core-iteration-trait).

<!-- {"fixture":"reference_denied_by_value_self_bound.wado"} -->

```wado
fn size_of<T: Size>(t: T) -> i32 {
    return t.size();
}

fn bump<affine T: Bump>(t: T) -> i32 {
    return t.bumped();
}

export fn run() {
    let mut c = Counter { n: 1 };
    assert size_of(&c) == 1;
    assert bump(c) == 2;
    assert bump(&mut c) == 2;
}
```

The last call is a compile error: `&mut Counter` does not implement `Bump`.

### Bounds on Generic Traits

A bound that writes no argument names the declared default. `T: Add` is
`Add<Self>` (see [Arithmetic Operator Traits](./spec-standard-traits.md#arithmetic-operator-traits)),
which `impl Add for Cm` answers and `impl Add<Inch> for Cm` does not. A
parameter with no default takes a written argument (see
[Generic Associated Types](#generic-associated-types)): `T: Pick<String>` holds
only for `impl Pick<String>`.

A bound that writes an argument asks for that argument. `T: Add<Inch>` reaches
`impl Add<Inch> for Cm`. On an `Inch` receiver it reaches `impl Add for Inch`,
whose `Rhs` is the restated `Self`.

Two bounds on one trait are two obligations, each asking for what it writes.
Under `trait Pick<K = i32>`, `T: Pick + Pick<String>` asks for `impl Pick<i32>`
as well as `impl Pick<String>`. A method call on such a parameter reads the
bound that writes arguments. The trait is one either way, so naming it selects
nothing.

Bounds writing several argument lists of one trait are an overload set, and a
call selects among them as among impls (see
[One Trait at Two Argument Lists](#one-trait-at-two-argument-lists)). Under
`T: Take<i64> + Take<i32>`, `t.take(n)` with `n: i32` reads `Take<i32>`, and
`t.take(42)` is ambiguous: neither bound comes first for being written first.
A closure argument is read as at a call that cannot wait, so a pair differing
only in a function type's row leaves it ambiguous.

An impl and a bound already in scope read a written argument differently.

An impl answers a bound only where every position agrees, each side counting
the trait's declared default where it wrote nothing. `impl Conv<i32> for Holder`
does not answer `U: Conv` when `Conv` declares `X = String`.

A bound already in scope supplies a bare request whatever it writes, and a
supertrait does the same. `T: Conv<i32>` supplies `Conv`, and
`trait Gauge: Measure<i32>` supplies `Measure`. Nothing is chosen at such a
request. The bound is already fixed, and the question is only whether the trait
is among what the parameter carries.

An impl writing `Self` as a trait argument says its own target, so
`impl Add<Self> for Feet` and `impl Add<Feet> for Feet` are one impl.

`Self` in a bound names the type the surrounding declaration implements. A
`trait` binds one and an `impl` binds one. A free function binds none, so `Self`
anywhere in a free function's bounds is an error, and the error names the type
parameter to write instead. A `struct` or `variant` declaration implements no
type, so a bound on its own parameter is the same error. The position in the
bound makes no difference: a trait argument (`T: Uses<Self::Item>`) and an
associated-type constraint nested under one
(`T: Sink<Cb = fn(Self::Item) -> i32>`) are both rejected. Rust rejects the same
spelling.

These rules hold wherever a bound is written: on a type parameter, on a
supertrait (`trait Gauge: Measure<i32>`), or on an associated type
(`type Item: Measure<i32>`). A bound's arguments are spelled where it is written.
So the supertrait clause of `trait Gauge<X>: Measure<X>` names the trait's own
parameter, and supplies `Measure<i32>` under `T: Gauge<i32>`. A position the
clause leaves out takes the declared default there too, so `trait A<T>: B<T>`
over `trait B<X, Y = i32>: C<Y>` supplies `C<i32>`.

A bound's arguments are written in the body's own parameter space, so what they
name is settled at each instantiation. `T: Make<U>` reaches
`impl Make<String>` once the call settles `U` to `String`, and
`T: Make<T::Base>` reaches it once `T` is a type whose `Base` is `String`. A
projection nested inside an argument is answered the same way:
`Make<List<T::Base>>` reaches `impl Make<List<String>>`. A call through the
bound reaches the impl that satisfied the bound.

A bound settles what its arguments leave open where its subject is settled and
one impl of the trait applies to it: the arguments are that impl's, as a call of
the trait's method on the subject would read them. A blanket that applies
counts as the subject's own impl does. A subject that is a type parameter has
the one bound in force on it instead. Where several apply at different
arguments, the bound settles nothing and the expected type or a later use
chooses, as among the members of an overload set.

A numeric literal's type is a default that settles last, so the one impl
chooses it first: `put(&one, 1)` under `fn put<A, T: Sink<A>>(t: &T, a: A)`
takes `1` as `i64` where `One` has `Sink<i64>` alone. Where several impls
apply, or the literal cannot take the one impl's type, the literal takes its
default and the bound is asked there.

<!-- {"fixture":"spec_traits_bound_settles_argument.wado"} -->

```wado
fn first_of<A, T: Source<A>>(t: &T) -> A {
    return t.first();
}

test {
    let v = first_of(&One { n: 7 });           // `One` has `Source<i32>` alone
    let s: String = first_of(&Two { n: 7 });   // `Two` has two: the annotation chooses
    assert `${v}` == "7" && s == "7";
}
```

A bound may pin an associated type (`T: Mul<Output = T>`). The impl that answers
it must bind that type as the pin says, wherever the bound is written: a
supertrait clause's pin is owed by every impl of the subtrait, and an associated
type's declared bound by every impl's binding of it. Each impl reads `Self` in
the clause as itself: its target as written, `&A` on `impl … for &A`, and
`Self::X` as its own binding, whatever other arguments the target implements the
trait at.

### Bounding an Associated Type

A bound may ask traits of an associated type: `T: Holder<Item: Ord + Display>`.
The impl that answers the bound must bind `Item` to a type implementing both.
The clause goes where a pin goes, after the trait's own arguments, and the two
mix in any order: `T: Mix<i32, Left = bool, Right: Eq>`.

It holds in every position a bound is written:

- On a type parameter, each call owes it for the type it passes, and the body
  has it: under `H: Holder<Item: Ord>`, `H::Item` is `Ord`. An impl whose header
  writes it applies only to a type that meets it.
- On a supertrait, `trait Ranked: Holder<Item: Ord>`, every `impl Ranked` owes
  it, and `R: Ranked` supplies it.
- On an associated type, `type Slot: Holder<Item: Ord>`, every impl's binding of
  `Slot` owes it, and `T::Slot::Item` is `Ord`.

<!-- {"fixture":"spec_traits_assoc_type_bound.wado"} -->

```wado
fn larger<H: Holder<Item: Ord + Display>>(a: &H, b: &H) -> String {
    let x = a.held();
    let y = b.held();
    return if x < y { `${y}` } else { `${x}` };
}

trait Ranked: Holder<Item: Ord> with () {}

impl Ranked for Num {}

fn outranks<R: Ranked>(a: &R, b: &R) -> bool {
    return a.held() > b.held();
}

test {
    assert larger(&Num { n: 1 }, &Num { n: 2 }) == "2";
    assert outranks(&Num { n: 2 }, &Num { n: 1 });
}
```

The clause adds to the bounds the trait declares on the associated type, and
removes none. It may itself say something of an associated type:
`T: Shelf<Slot: Holder<Item: Ord>>`. A name the trait neither declares nor
inherits is an error, and so is a generic associated type, which is no one type.
A `fn(…)` signature is an error in it, as it is in a supertrait clause and on an
associated type's declaration: no impl answers one. So is `affine`, which marks
a parameter and names no trait.

### Naming an Associated Type Under Several Bounds

A pin to a type parameter settles that parameter. Once the call settles `T`, the
bound `T: Mix<i32, Out = P>` settles `P` to the `Out` of the impl the bound's
arguments reach, `impl Mix<i32>`. The call never names `P`. Where the call does
settle `P` through an argument, the two must agree.

In the body, the type a pin names is the associated type, so it has every bound
the associated type has: those the trait declares on it, and those a bound in
scope asks of it. Under `trait Holder { type Item: Ord; }`,
`H: Holder<Item = A>` makes `A` be `Ord`, and so does
`H: Holder<Item = A, Item: Ord>` where the declaration asks nothing. A
parameter's own list need not repeat such a bound, and a call owes nothing more
for it: the impl that answers `H: Holder` has met it. Whether a parameter may be
affine is its own mark's to say
([Affine Types](./spec-affine.md#generic-code)).

The same holds of a type built over a parameter: `H: Holder<Item = List<A>>`
makes `List<A>` be `Ord`. It says nothing of `A`, since an impl for `List<A>`
need not ask `Ord` of `A`. Where an impl would answer for the type as well, the
bound answers ahead of it.

> Not yet implemented: a pin gives the type it names no bound.

`T::Out` is ambiguous where two of `T`'s bounds declare `Out`, whatever they
pin it to. Two argument lists of one trait are two such bounds. A bound whose
trait declares `Out` answers ahead of one inheriting it, whichever is written
first: under `T: Sub + Root<bool>` with `trait Sub: Root<i32>`, `T::Out` is
`Root<bool>`'s. A pin on the bound that does not answer says nothing of it:
under `T: Sub<Out = i64> + Root<bool>`, `T::Out` is no `i64`. Where two bounds
that each declare `Out` pin it to one type, the signature writes that type, as in
`T: Add<Output = T> + Mul<Output = T>` returning `T`. Wado has no qualified
form such as `<T as Mix<i32>>::Out`. A signature pins each `Out` to a parameter
of its own and writes that parameter instead:

<!-- {"fixture":"spec_traits_pin_per_argument_list.wado"} -->

```wado
fn both<T: Mix<i32, Out = P> + Mix<String, Out = Q>, P, Q>(t: &T) -> [P, Q] {
    return [t.mix(1), t.mix("")];
}

test {
    let [n, empty] = both(&X {}); // P = i64, Q = bool
    assert n == 1 && empty;
}
```

A turbofish that names `T` names `P` and `Q` too.

## Coherence and Orphan Rules

Wado enforces coherence: an impl is written once. Two impls are one when they
name the same trait at the same argument list, write the same target, and bound
their parameters the same way. A parameter's name and the order its bounds are
listed in do not tell them apart. The second is rejected where it is written,
since nothing could rank the two. The orphan rules below keep two packages from
each writing one.

That is a rule about where impls may be written, not about how many apply to a
call. Impls that differ in target or bounds may reach one receiver: a specific
impl beside a general one, or two blankets whose bounds the receiver both
satisfies. [Method Resolution](#method-resolution) orders those, and reports at
the call the ones it cannot.

### Package Boundary

The unit of coherence is the package
([The Modules of a Package](./spec-packages.md#the-modules-of-a-package)). A
type or trait is local when a module of the current package declares it, and
foreign otherwise: a dependency's, and the standard library's (`core:*` and
`wasi:*`). A Wasm asset belongs to the package that imports it, but what it
declares is foreign.

### The Orphan Rule

For `impl<P1..Pn> Trait<A1..Am> for T0`, the implementation is valid if and only if at least one of these conditions holds:

1. `Trait` is local (defined in the current package), or
2. The sequence `T0, A1, A2, …, Am` contains a local type at some position `i`, and no uncovered type parameter appears at any position `j < i`.

#### Uncovered type parameter

A type parameter `Pk` is _uncovered_ at position `i` if the type at position `i` is literally `Pk` (bare, not wrapped inside another type constructor). `List<Pk>` is covered; `Pk` alone is uncovered.

#### Fundamental types

`&T` and `&mut T` are _fundamental_: they are looked through when checking positions. `impl Trait for &LocalType` counts as having `LocalType` at position `T0`.

### Examples

| Implementation                       | Verdict   | Reason                                                     |
| ------------------------------------ | --------- | ---------------------------------------------------------- |
| `impl Eq for MyStruct`               | Allowed   | `MyStruct` is local (T0 is local)                          |
| `impl MyTrait for String`            | Allowed   | `MyTrait` is local                                         |
| `impl<T: Eq> Eq for MyBox<T>`        | Allowed   | `MyBox` is local (T0 is local)                             |
| `impl From<MyError> for String`      | Allowed   | `MyError` (local) at A1, no uncovered param before it      |
| `impl<T> From<MyType<T>> for String` | Allowed   | `MyType` (local head) at A1, no uncovered param before it  |
| `impl<T> From<T> for MyType`         | Allowed   | `MyType` is local at T0, reached before T1=`T`             |
| `impl Eq for String`                 | Forbidden | Both `Eq` and `String` are foreign                         |
| `impl Eq for List<i32>`              | Forbidden | `Eq` foreign, `List` (head of T0) is foreign               |
| `impl<T> Eq for T`                   | Forbidden | T0 is uncovered type parameter, `Eq` is foreign            |
| `impl<T> From<T> for String`         | Forbidden | T0=`String` (foreign), T1=`T` (uncovered) before any local |
| `impl From<String> for i32`          | Forbidden | T0=`i32` (foreign), A1=`String` (foreign), no local found  |

### Rationale

The orphan rule prevents two packages from independently providing `impl Trait for Type` for the same `(Trait, Type)` pair, which would make method resolution ambiguous when both packages are used together. By requiring something local, either the trait or a type the sequence rule reaches, every valid implementation is "owned" by exactly one package.

The sequence rule, in the style of RFC 2451, allows `impl From<LocalError> for String` although `String` is foreign. `LocalError` appears in the trait's type argument at position A1, with no uncovered type parameter before it. This makes it unnecessary to define a mirror `Into` trait just to work around stricter rules.

### Inherent Impls

An inherent impl (`impl Type { … }`, with no trait) may only be written in the
package that owns the type: the self type's head constructor must be local.

| Implementation           | Verdict   | Reason                                             |
| ------------------------ | --------- | -------------------------------------------------- |
| `impl MyStruct { … }`    | Allowed   | `MyStruct` is local                                |
| `impl<T> MyBox<T> { … }` | Allowed   | `MyBox` (head) is local                            |
| `impl i32 { … }`         | Forbidden | `i32` is foreign                                   |
| `impl String { … }`      | Forbidden | `String` is foreign                                |
| `impl<T> Array<T> { … }` | Forbidden | `Array` is foreign                                 |
| `impl List<u8> { … }`    | Forbidden | `List` (head) is foreign, even when fully concrete |

This mirrors the trait-impl rationale: if two packages could each add inherent
methods to the same foreign type, their methods would collide. To extend a
foreign type from another package, define a local trait and implement it for
that type (`impl MyExt for String`). The orphan rule above permits this because
the trait is local. The owning package may spread inherent impls across its own
modules, as `core` does for `String`, `Array<T>` and `List<T>`.

### Specific Impls Win

Two impls of one trait may cover a type when one is written for a single
instantiation and the other is generic over the head:

<!-- {"fixture":"spec_traits_specific_wins.wado"} -->

```wado
impl<T> Tag for Box<T> { fn tag(&self) -> String { return "general"; } }          // general
impl Tag for Box<i32> { fn tag(&self) -> String { return "specific"; } }          // specific — wins for Box<i32>

impl<..T> Tag for [..T] { fn tag(&self) -> String { return "general"; } }         // general
impl Tag for [i32, i32] { fn tag(&self) -> String { return "specific"; } }        // specific — wins for [i32, i32]

test {
    assert Box { v: 1 }.tag() == "specific" && Box { v: "s" }.tag() == "general";
    assert [1, 2].tag() == "specific" && [1, "s"].tag() == "general";
}
```

The specific impl applies to the instantiation it names; every other
instantiation takes the general one. Declaration order does not matter. This is
the generality rank of [The Order](#the-order), which also puts either of these
above a value blanket (`impl<T: Bound> Tag for T`).

The trait's arguments are read the same way. An impl writing them wins over one
leaving a parameter there, at the argument list both reach, whether a call names
the trait through an operator, a method or a bound:

<!-- {"fixture":"impl_trait_arg_specific_wins.wado"} -->

```wado
impl Add<String> for Tag { type Output = String; fn add(&self, rhs: &String) -> String { return `${self.name}:${*rhs}`; } }      // specific — wins for String
impl<R: Text> Add<R> for Tag { type Output = String; fn add(&self, rhs: &R) -> String { return `${self.name}~${rhs.text()}`; } } // general

fn joined<A: Add<U, Output = String>, U>(a: A, u: U) -> String {
    return a + u;
}

test {
    let t = Tag { name: "x" };
    let s: String = "y";
    assert t + "y" == "x:y" && t + Name { s: "y" } == "x~y";
    assert t.add(&s) == "x:y" && t.add(&Name { s: "y" }) == "x~y";
    assert joined(t, "y") == "x:y" && joined(t, Name { s: "y" }) == "x~y";
}
```

Two impls that both leave the argument to the call cover the same function
wherever both bounds hold, and nothing ranks them, so a call reaching both
reports as two head impls do ([Ambiguity](#ambiguity)).

This holds only for a trait impl, where the trait gives both methods one
signature. An inherent impl carries no such contract, so two inherent blocks
that reach a common receiver may not both define one method name:

<!-- {"fixture":"spec_traits_inherent_duplicate.wado"} -->

```wado
impl<T> Box<T> { fn a(&self) -> String { return "any"; } }
impl Box<i32> { fn a(&self) -> i32 { return self.v; } }   // ERROR: duplicate definition of `a`
```

Inherent blocks that reach no receiver in common may share a name.

Two variadic impls of one trait are separated as two head impls are. A tuple
takes the one whose bounds it meets, and one meeting both reports at the call
([Ambiguity](#ambiguity)):

<!-- {"fixture":"spec_traits_variadic_bounds.wado"} -->

```wado
impl<..T: Small> Tag for [..T] { fn tag(&self) -> String { return "small"; } }
impl<..T: Flag> Tag for [..T] { fn tag(&self) -> String { return "flag"; } }

test {
    assert [1, 2].tag() == "small" && [true, false].tag() == "flag";
}
```

A trait's own arguments separate them too, since they make the two impls of
different traits:

<!-- {"fixture":"spec_traits_variadic_args.wado"} -->

```wado
impl<..T> Conv<i32> for [..T] { fn conv(&self, x: i32) -> String { return "i32"; } }          // OK
impl<..T> Conv<String> for [..T] { fn conv(&self, x: String) -> String { return "String"; } } // OK — a different trait

test {
    assert [1, true].conv(7 as i32) == "i32" && [1, true].conv("s") == "String";
}
```

### One Trait at Two Argument Lists

Wado has no function overloading. A module declares a free function name once
([Calls](./spec-functions.md#calls)), a type an inherent method name once
([Several Impl Blocks](./spec-functions.md#several-impl-blocks),
[Specific Impls Win](#specific-impls-win)), and a trait declaration a method
name once. Arity never tells two apart; default arguments cover optional
parameters.

The one overload set is one trait implemented for one type at several argument
lists. Each impl is legal, and the call's arguments choose between them:

<!-- {"fixture":"spec_traits_overload_select.wado"} -->

```wado
impl Take<A> for bool { fn take(&self, x: A) -> String { return "A"; } }
impl Take<B> for bool { fn take(&self, x: B) -> String { return "B"; } }

test {
    let f = true;
    let a: A = A { v: 1 };
    assert f.take(B { v: 1 }) == "B";   // OK: a named struct literal selects Take<B>
    assert f.take(a) == "A";            // OK: the local's declared type selects Take<A>
}
```

A trait is identified by its declaration, never by its spelling: an alias names
the trait it aliases, and two modules' same-named traits stay two traits. An
argument list is identified by its resolved types, so `Take<Alias>` and
`Take<A>` name one list. Every member of the set shares one declaration, so all
take the same number of arguments.

Any argument whose type the call site fixes selects: a local, a field read, a
call's return type, a method call's return type, an operator's result, a cast,
an associated constant, an enum case. `if` and `match` select by what their
branches agree on, and a block by its trailing statement.

A range, or a named literal of a generic struct, selects by its head type alone.
`0..<n` is a `RangeExclusive` whatever its endpoints are, which is enough to tell
`Index<i32>` from `Index<RangeExclusive<i32>>`. Two impls sharing that head,
such as `Take<RangeExclusive<i32>>` beside `Take<RangeExclusive<i64>>`, stay
ambiguous for such an argument.

A function argument selects by its type, row included. A function named as a
value has the row its declaration states, and a closure the row its body
performs. A function admits every parameter it could be passed to, so a
closure admits only function types, and a row admits every row that holds it.
The candidates taking every function argument's row exactly win, where there
are any, and among those the ones taking every type exactly, `fn` over
`fn mut`. Each tier judges all the arguments together, so two candidates exact
at different arguments are ambiguous. A call whose candidates differ only in
the rows a closure argument could meet is selected once the closure's body is
walked.

<!-- {"fixture":"trait_overload_selects_by_function_effects.wado"} -->

```wado
export fn run() with Stdout {
    let s = S {};
    assert s.take(quiet) == 1;
    assert s.take(loud) == 2;
    assert s.take(|| {}) == 1;
    assert s.take(|| { println("closure"); }) == 2;
    assert through_bound(&s) == 12;
    // A subscript's element as the receiver waits for the closure too.
    let xs: List<S> = [S {}];
    assert xs[0].take(|| {}) == 1;
    assert xs[0].take(|| { println("element"); }) == 2;
    // The candidates agree on the parameter types, which type `x`.
    assert s.apply(|x| x + 1) == 2;
    assert s.apply(|x| { println("printed"); return x; }) == 20;
}
```

These carry nothing to select on and admit every candidate: a compound literal
(a tuple, an anonymous struct, a list, a spread), `?`, a tuple comprehension, a
labeled block, a tagged template, a static call `Type::f(…)`, and a function
named as a value whose type or effect parameters the expected type settles. A
name the argument binds for itself (a block's `let`, a match arm's pattern) is
read the same way.

Selection is unique-or-error, with no ranking. An argument whose type the call
site does not pin admits every candidate it could coerce to and never selects
one. A bare literal is the main case, since it could coerce to several widths,
so a literal-only distinction stays ambiguous:

<!-- {"fixture":"spec_traits_overload_literal.wado"} -->

```wado
impl Take<i32> for bool { fn take(&self, x: i32) -> i32 { return 32; } }
impl Take<i64> for bool { fn take(&self, x: i64) -> i32 { return 64; } }

test {
    let f = true;
    f.take(42);                  // ERROR: the arguments do not select
}
```

A cast or the trait turbofish selects instead:

<!-- {"fixture":"spec_traits_overload_pinned.wado"} -->

```wado
test {
    let f = true;
    assert f.take(42 as i64) == 64;           // OK: the cast selects Take<i64>
    assert Take::<i64>::take(&f, 42) == 64;   // OK: the trait turbofish pins the list
}
```

So does the type the context expects of the call's result, once the arguments
have narrowed the set: a `let` annotation, a parameter, a return. It selects as
an annotated argument does, on a method call, a static call, and a call through
bounds, and it never overrides the arguments: where no survivor returns that
type, selection proceeds as if the context expected nothing.

<!-- {"fixture":"trait_overload_selected_by_expected_return.wado"} -->

```wado
test "a static call" {
    let n: i32 = X::mk();
    let s: String = X::mk();
    assert n == 1;
    assert s == "mk";
}
```

This is deliberate: letting the literal's default type decide would make
adding an `impl Take<i32>` silently retarget every existing call that meant
`Take<i64>`. The error names each argument that came up empty and why, so it
says whether an annotation would fix the call.

An impl that leaves a trait argument to the call
(`impl<T: Show> Take<T> for bool`) joins the set too. It names the list the
argument's type fixes, so an `i64` argument reaches `Take<i64>` through it and
through `impl Take<i64> for bool` alike. An argument whose type the call does
not pin fixes no list, and the impl names every list the argument could take: a
bare literal reaches several through it, and stays ambiguous beside the written
impl as it does beside another width. An operator's right operand and a
subscript's key select as an argument does.

Survivors naming one trait instantiation are ranked as any candidates are, which
is where [Specific Impls Win](#specific-impls-win) applies. Survivors naming
several instantiations are ambiguous; there is no best match, only a unique one.
Once one impl is selected, the arguments are typed against its signature as for
any call, so a literal coerces to the chosen parameter type and its range is
checked there. Selection never reads a literal's value, and reads effects only
in a function argument's row: the chosen method's `with` clause is checked
afterwards.

No survivor is a different error from ambiguity. Every argument was admitted by
what it could be, so no candidate admitting it means no impl accepts the
arguments, and the error lists what the overload set does take:

<!-- {"fixture":"error_trait_argument_no_overload.wado"} -->

```wado
trait Take<T> with () {
    fn take(&self, v: &T) -> i32;
}

impl Take<i32> for bool {
    fn take(&self, v: &i32) -> i32 {
        return *v;
    }
}

impl Take<String> for bool {
    fn take(&self, v: &String) -> i32 {
        return v.len() as i32;
    }
}

export fn run() {
    let c = 'x';
    // error: no overload of 'take' accepts these arguments: the candidates are
    // 'Take<i32>' and 'Take<String>'
    assert true.take(&c) == 1;
}
```

A newtype receiver inherits its base's impls as candidates, and the same
selection applies to them.

Operators and indexing resolve their impl by operand type on the same principle.
That is why `List<T>` implements `Index<i32>`, `Index<RangeExclusive<i32>>`, and
`Index<RangeInclusive<i32>>` at once, and why the same impls answer the method
spelling, `l.index(i)`.

A trait's associated function obeys the same rule. It has no receiver to fix
`Self`, so the type is written out, and the arguments choose among the impls
that declare the function, each read against the parameter written for it. Rust
needs `<M as Enc<A>>::make` here:

<!-- {"fixture":"spec_traits_overload_static.wado"} -->

```wado
impl Enc<A> for M { fn make(v: A) -> i32 { return 1; } }
impl Enc<B> for M { fn make(v: B) -> i32 { return 2; } }

test {
    assert M::make(A { }) == 1;  // selects Enc<A>
    assert M::make(B { }) == 2;  // selects Enc<B>
}
```

`Type::from(x)` and `Type::try_from(x)` select this way among the type's `From`
and `TryFrom` impls, before `x` is typed. One admitted impl supplies the
argument's expected type, so `Wrapper::from(42)` beside `From<String>` and
`From<i64>` takes `From<i64>` and types `42` as `i64`. Several admitted impls
are ambiguous, and since `from` has no `self` the fix is a cast on the argument:

<!-- {"fixture":"spec_traits_from_literal.wado"} -->

```wado
impl From<i32> for Wrapper { fn from(v: i32) -> Wrapper { return Wrapper { v: v as i64 }; } }
impl From<i64> for Wrapper { fn from(v: i64) -> Wrapper { return Wrapper { v }; } }

test {
    let w = Wrapper::from(42);   // ERROR: a literal argument admits 'i32' and 'i64'
}
```

The cast selects:

<!-- {"fixture":"spec_traits_from_cast.wado"} -->

```wado
test {
    assert Wrapper::from(42 as i64).v == 42;    // OK
}
```

An integer literal coerces to an integer newtype, so `From<i64>` beside
`From<Meters>` (`type Meters = i64`) is ambiguous for it rather than silently
primitive. An argument known only by its head does not preselect: several
same-head impls answering it is the expected reading, and typing the argument
settles it. An inherent static `from` beside `From` impls is the type's own
function and answers without selection.

Argument selection never crosses trait lines, since impls of different traits
share no contract. Two traits declaring one method name for one receiver are
the two-trait [ambiguity](#ambiguity), whatever the arguments.

Rationale: [WEP: Overload Resolution](./wep-2026-07-31-overload-resolution.md).

## Trait Derivation

The compiler writes some trait impls itself, each where its trait's policy
below says. [Serialization](./spec-serialization.md) covers what the derived `Serialize` and
`Deserialize` impls write.

### Derivation Policy

Each prelude trait follows one policy for when an impl exists:

| Policy    | `T: Trait` holds when                                                             | Traits                                                     |
| --------- | --------------------------------------------------------------------------------- | ---------------------------------------------------------- |
| on demand | every member of `T` satisfies the trait                                           | `Eq`, `Ord`, `Default`, `Hash`, `Serialize`, `Deserialize` |
| total     | always                                                                            | `Inspect`                                                  |
| written   | an impl is written, `T` is a plain `enum`, or `T` is a newtype whose base has one | `Display`                                                  |
| explicit  | an impl is written                                                                | every user-defined trait                                   |

One exception narrows the on-demand row. `Default` asks that every field carry a
default expression, not that every member satisfy `Default`, so only a struct
derives it ([Auto-Derivation](./spec-standard-traits.md#auto-derivation)).

`Eq` and `Ord` on one type come from one source. A type with a written `Ord`
and no written `Eq` gets its `Eq` from `cmp`, not from its members:
`a == b` is `a.cmp(&b) == Ordering::Equal`. A type with a written `Eq` derives
no `Ord`, so a use that needs one is a compile error until `cmp` is written
too. A newtype writing `eq` alone inherits no `Ord` from its base either, and a
newtype over it none from it.

[Ord - Ordering](./spec-standard-traits.md#ord---ordering) says what holds when
both are written.

`Hash` follows the same source. A derived `hash` feeds the members a derived
`eq` compares, and a written `eq` or `cmp` may equate values whose members
differ. So a type writing either derives no `Hash`, and a newtype writing one
inherits none from its base: a use that needs one is a compile error until
`hash` is written too.

Each instance of a generic declaration reads this rule by the impls that reach
it. An `Eq` taken from `cmp` holds wherever the written `Ord` does, so
`impl<T: Ord> Ord for Ranked<T>` makes `Ranked<T>` an `Eq` where `T: Ord`, and
`impl Ord for Ranked<i32>` takes `Eq` from `cmp` at `Ranked<i32>` alone, leaving
every other `Ranked` to derive both from its members. Likewise
`impl Eq for Named<i32>` withholds `Ord` from `Named<i32>` only. A reference
reads no row: its `Eq` and `Ord` are the prelude's, which compare what it
points to.

A [marker](#compiler-synthesized-impl) asks for the impl this rule gives. So
`impl Eq for T;` beside a written `cmp` takes `Eq` from `cmp`, and
`impl Ord for T;` beside a written `eq`, or `impl Hash for T;` beside a written
`eq` or `cmp`, is an error.

An on-demand impl is generated only where a use needs it, not for every declared
type. For `Eq` and `Ord` that use is an operator, a comparison method, or a
bound; for `Default`, a `T: Default` bound or a `T::default()` call; for `Hash`
and serde, a bound. A [marker](#compiler-synthesized-impl) needs one too.

A `fn`-typed member blocks `Eq`, `Ord`, `Hash`, and serde. A plain `enum` and a
`flags` type have no members, so they satisfy `Eq`, `Ord`, `Hash`, and serde
outright. [Auto-derived Traits](./spec-types.md#auto-derived-traits) says what
each derived `Eq` and `Ord` compares.

A generic declaration derives once, for every instantiation whose type
arguments satisfy the trait: `Pair<T>` is `Eq` where `T: Eq`.

A written `impl Trait for T { … }` wins over a derived one for every kind of
type, an `enum`, a `flags` type, and a newtype included. It wins only for the
instances it reaches. `impl<T> Eq for Pair<T, i32>` answers for
`Pair<String, i32>`, and `Pair<i32, i64>` still derives. An impl reaches every
instance of its head only when its target writes each argument as a distinct
type parameter. A concrete argument or a repeated parameter narrows it to some
instances, and a reference, a tuple, `()`, or a function type is one shape at a
time.

`Inspect` holds for every type, a type parameter included. A user-defined trait
is never derived.

### Compiler-Synthesized `impl`

A marker `impl Trait for Type;` (a semicolon instead of a block) asks the
compiler to write the impl's methods. It is accepted for `From`, `Serialize`,
`Deserialize`, `Eq`, `Ord`, `Hash`, `Default`, and `Inspect`, on a struct, enum,
variant, or flags type, except where the trait narrows it: `Default` derives
only for a struct ([Auto-Derivation](./spec-standard-traits.md#auto-derivation)),
and `From` only for a variant
([Deriving `From` for a Variant](./spec-standard-traits.md#deriving-from-for-a-variant)).

<!-- {"fixture":"spec_traits_marker_impl.wado"} -->

```wado
use { Serialize, Deserialize } from "core:serde";

struct User {
    name: String,
    age: i32,
}

impl Serialize for User;      // compiler generates serialize method
impl Deserialize for User;    // compiler generates deserialize method

test {
    let json = to_string(&User { name: "Ann", age: 30 }).unwrap();
    assert json == `{"name":"Ann","age":30}`;
    assert from_string::<User>(json).unwrap().age == 30;
}
```

For `Eq`, `Ord`, `Hash`, `Default`, and serde, a marker is also a conformance
check. A type that is not eligible is a compile error at the marker's own span,
with a reason chain:

<!-- {"fixture":"spec_traits_marker_ineligible.wado"} -->

```wado
struct Handler { cb: fn(i32) -> i32 }

impl Eq for Handler;
// compile error: cannot derive `Eq` for `Handler`: not every field/case implements `Eq`
```

A bound that does not hold is only unsatisfied where it is asked; only a marker
fails at its own span. An `Inspect` marker always passes.

A `Display` marker is rejected, since `Display` is not derived for an arbitrary
type. Write an `impl Display` with a `fmt` body, or rely on the one a plain enum
or a newtype has.

### Format Traits

`${x:?}` and `${x:#?}` render through `Inspect`, which every type has, so they
need no bound.

`${x}` renders through the type's `impl Display`. The primitives and `String`
have one. So do the prelude's sequences, tuples and ranges, where their elements
allow it. A plain enum renders its bare case name, and a newtype inherits its
base's impl. Any other struct or variant needs a hand-written `impl Display`.
Without one, `${x}` is a compile error, and `${x:?}` gives the debug form.

So a `T: Display` bound certifies a real string representation, and
`String::push_display` takes any `Display`. `${x:#}` is the
[alternate form](./spec-literals.md#alternate-form).

A hole of a generic type meets the trait its specifier selects only through the
bounds its item declares. A type character asks for its own trait the same
way: `${x:x}` over `x: T` needs `T: LowerHex`, which `T: Display` does not
supply.

<!-- {"fixture":"spec_traits_format_bounds.wado"} -->

```wado
fn describe<T>(v: &T) -> String { return `${*v:?}`; }         // any type
fn label<T: Display>(v: &T) -> String { return `${v}`; }     // requires a `Display`

test {
    assert describe(&Point { x: 1, y: 2 }) == "Point { x: 1, y: 2 }";
    assert label(&42) == "42";
}
```

> Not yet implemented: a template string checks a hole of a generic type only
> once the item is instantiated, so it asks for no bound, and the error names
> the instantiated type at the hole.

Rationale: [WEP: Trait Derivation Policy](./wep-2026-06-25-trait-derivation.md).
