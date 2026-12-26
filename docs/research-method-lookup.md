# Research: Who May Add a Method to a Type

What does `x.m()` mean, and may code outside the type's own package change it?
This survey collects how other languages answer, and what their users and
designers say went wrong. It feeds the redesign of
[Method Resolution](./spec-traits.md#method-resolution). Everything here was read
from the sources listed at the end, as they stood on 2026-12-26.

## Two families

A language either lets outside code add names after the dot, or does not.

| Language | Outside code adds a name | What selects among them                   | Two names collide                     |
| -------- | ------------------------ | ----------------------------------------- | ------------------------------------- |
| Rust     | a trait impl             | the traits in scope                       | the type's own wins, else an error    |
| Swift    | an extension             | since SE-0444, the modules a file imports | an error, or one silently shadows     |
| C#       | an extension method      | the namespaces a file imports             | the type's own wins, without a report |
| Kotlin   | an extension function    | the names a file imports                  | not read for this survey              |
| Go       | never                    | nothing to select                         | cannot arise from outside             |
| Carbon   | never                    | nothing to select                         | an error in the class definition      |

## The closed family

### Go

A receiver's base type "must be declared in the same package as the method".
Ian Lance Taylor gave the reason on golang-nuts: without the rule, the set of
interfaces a type satisfies would depend on which package was using the type.
Go's interfaces are satisfied by method sets, so this reason is stronger there
than in a language where an impl is written out. The proposal to lift the rule,
golang/go#21401, is closed.

### Carbon

Carbon has Rust's traits, as interfaces with written impls and an orphan rule,
and closes the dot. The author of a class writes `extend impl as Vector` inside
it, and `Vector`'s names join the class. Any other impl adds no name:

> Unlike Swift and Rust, we don't allow a type's API to be modified outside its
> definition. So in Carbon a type's API is consistent no matter what is
> imported, unlike Swift and Rust.

- An impl that adds no name is called by a qualified name after the dot,
  `p1.(Vector.Scale)(2.0)`, so a chain survives.
- Inside a generic body, a bound's names are called plainly.
- Extending two interfaces that share a name is an error in the class. The
  author leaves `extend` off one of them.

## What the open family regrets

### Rust

mcyoung, in "Better Trait Resolution in Rust", names two hazards:

- The owner of a type adds a method, and it overrides direct calls to a trait's
  method of that name, "even if the type owner is unaware of the trait method".
- Two traits are in scope, one adds a method the other has, and the call breaks.
  Neither owner needs to know of the other.

The qualified form that avoids both does not chain, "so it doesn't get used".
The post proposes Carbon's model for Rust:

- `x.Trait::method()`, a qualified call after the dot.
- Three modes of impl. An internal one is part of the type and needs no import.
  An external one is only called by its qualified name. An extension one is
  today's behaviour.
- `Clone` and `Iterator` want to be internal. `Debug` wants to be external,
  since nobody means to write `foo.fmt()`.
- Having no internal mode is blamed for the spread of `prelude` modules.

The language team reached the internal half by itself. RFC 2375 makes an impl
`#[inherent]`, so its methods need no import. The 2023 design meeting recorded
consensus that it is a good idea. The RFC is still open: its final comment
period was cancelled in 2024, over syntax and its overlap with delegation.

The second hazard is not theoretical. `Iterator::intersperse` could not be
stabilized, because `itertools` already adds a method of that name, and trying it
broke many popular crates. RFC 3624 answers with one more ranking rule: a
subtrait's method beats its supertrait's.

Eli Bendersky's complaint is about reading. `wv.write_u16()` on a vector comes
from a trait whose import never mentions the method, so a text search does not
find it.

### Swift

SE-0444 describes the open family with no import rule at all. A file calls
`"…".parse()`, which one library adds to `String`. Another file imports a second
library that adds its own `parse()`, and the first file stops compiling. The
proposal says this "harms local reasoning and results in confusing errors". Its
fix is Rust's rule: only what the file imports takes part.

A forum user reports the silent form. A client's own extension with the same
signature shadows the library's, and nothing is reported.

Swift also regrets the conformances themselves, not just their names. Jordan
Rose's "Swift Regrets" says arbitrary retroactive conformances should never have
been allowed, and SE-0364 now warns on one. Wado's orphan rule already forbids
them.

### C\#

The documentation says of an extension method with a member's signature that it
is "never called". Nothing reports it. Microsoft's own best practices tell a
library author to be cautious: a member added later makes the extension
uncallable, and an author who extends a type owned by another is at the owner's
mercy.

## What the open family gains

Every one of these languages keeps the feature, and its best uses are popular:
LINQ in C#, `itertools` and `rayon` in Rust. All three chain methods onto a
collection that another package owns. The closed family pays exactly there.

## What this says to Wado

- Choosing candidates by import and choosing them from the whole program each
  fail in a way another language has recorded. Swift moved from the second to
  the first, and Rust's users report trouble with the first.
- Both failures need outside code to add a name. Closing the dot removes both,
  and Carbon shows it works with traits, impls and an orphan rule like Wado's.
- A qualified call after the dot, `x.Trait::m()`, keeps the chain. Without it,
  mcyoung's experience is that the qualified form goes unused.
- A newtype is the other way to add a method. Wado's inherits its base's
  methods, which Rust's does not.
- Carbon asks the author which impls add names. Taking every impl in the type's
  own package asks nothing, but also adds names nobody means to call, as
  `Debug`'s `fmt`.

## Sources

Carbon:

- [Generics: Details](https://github.com/carbon-language/carbon-lang/blob/trunk/docs/design/generics/details.md)
- [Generics: Overview](https://github.com/carbon-language/carbon-lang/blob/trunk/docs/design/generics/overview.md)

Go:

- [The Go Programming Language Specification: Method declarations](https://go.dev/ref/spec#Method_declarations)
- [Why is it forbidden to add methods to an existing type?](https://groups.google.com/g/golang-nuts/c/6ByOnHww2jg)
- [golang/go#21401: ability to create and import methods for non-local types](https://github.com/golang/go/issues/21401)

Rust:

- [Better Trait Resolution in Rust](https://mcyoung.xyz/2023/04/04/trait-rez-wishlist)
- [RFC 2375: inherent trait implementation](https://github.com/rust-lang/rfcs/pull/2375)
- [Inherent trait impls RFC read design meeting](https://hackmd.io/-UXw35J3RVCnccgWnlYxig)
- [RFC 3624: Supertrait item shadowing](https://github.com/rust-lang/rfcs/blob/master/text/3624-supertrait-item-shadowing-v2.md)
- [Rust extension traits, greppability and IDEs](https://eli.thegreenplace.net/2022/rust-extension-traits-greppability-and-ides/)

Swift:

- [SE-0444: Member import visibility](https://github.com/swiftlang/swift-evolution/blob/main/proposals/0444-member-import-visibility.md)
- [SE-0364: Warning for Retroactive Conformances of External Types](https://github.com/swiftlang/swift-evolution/blob/main/proposals/0364-retroactive-conformance-warning.md)
- [Swift Regret: Retroactive Conformances](https://belkadan.com/blog/2021/11/Swift-Regret-Retroactive-Conformances/)
- [Extensions pollution](https://forums.swift.org/t/extensions-pollution/67455)

C# and Kotlin:

- [Extension members (C# Programming Guide)](https://learn.microsoft.com/en-us/dotnet/csharp/programming-guide/classes-and-structs/extension-methods)
- [Extension Methods Best Practices](https://devblogs.microsoft.com/vbteam/extension-methods-best-practices-extension-methods-part-6)
- [Kotlin: Extensions](https://kotlinlang.org/docs/extensions.html)
