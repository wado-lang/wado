# WEP: A Reference Is Read Only Where the Syntax Shows It

## Context

Wado has no auto-deref where a value is expected. Wado wants its rules to
predict what a program does, and the rule for when a reference is read as its
value is uneven. These comparisons were checked with `wado check`:

| Expression                          | Result   |
| ----------------------------------- | -------- |
| `&x == &y`, `x: i32`                | accepted |
| `&x < &y`, `x: i32`                 | error    |
| `&x == 1`, `x: i32`                 | error    |
| `k == "a"`, `k: &String`            | accepted |
| `r == t`, `r: &String`, `t: String` | accepted |
| `view == s`, `view: StrSlice`       | accepted |
| `a == b`, `a: i32`, `b: i64`        | error    |
| `rr.len()`, `rr: &&String`          | accepted |
| `r[0]`, `r: &List<i32>`             | accepted |

Writing `*` is not what costs a user here. What costs them is that they cannot
tell in advance which form is accepted: `==` takes two references and `<` does
not, and a `&String` compares with a `String` while a `&i32` does not compare
with an `i32`.

The `String` cases come from impls that let `==` span two types:

- `impl<T: AsStrSlice> Eq<String> for &T`
- `impl Eq<String> for StrSlice` and `impl Eq<StrSlice> for String`
- the supertrait `AsStrSlice: Eq<String>`

[String Views](./wep-2026-09-13-string-slice.md) added them for convenience, so
that a view compares with an owned string and a literal without a conversion.
They make `String` the one type whose comparisons cross types. Wado refuses
`i32 == i64` on purpose, so this convenience costs the consistency that refusal
buys. It is a defect in the design, not a convenience to keep.

Auto-deref where a value is expected would remove the friction and is rejected.
Whether it applies depends on the inferred expected type, which generics and
overloads decide, so a reader cannot see it at the expression. An affine value
cannot be copied implicitly in any case.

## Decision

### The rule

A reference is read as its referent only where the syntax shows the read. No
expression converts implicitly except a literal (see
[Literals](#a-string-literal-is-a-strslice-where-one-is-expected)). Every form
that reaches through a reference today falls under one of these:

| Form                                                    | Why it fits the rule                                                 |
| ------------------------------------------------------- | -------------------------------------------------------------------- |
| `*r`                                                    | the read itself                                                      |
| `r.field`, `r.method()`, `r[i]`                         | the postfix names a part of the referent                             |
| a pattern over a reference scrutinee (match ergonomics) | the pattern is the read, and its bindings are references             |
| `for let x of r`                                        | the loop is the read, through the reference's `IntoIterator`         |
| `&mut T` or `Shared<T>` where a `&T` is expected        | a reference becomes a reference with fewer rights, and reads nothing |

All of these are kept. Anything else that reaches the referent without `*` is an
error.

### Operators

A pair of references has every operator its referent has, and answers what the
referents answer. `&x < &y` and `&x + &y` are accepted for `x: i32`. A generic
body such as `List<&X>::contains` needs `&X: Eq`, so references cannot simply
carry no operators.

A reference paired with a value has no operator. `&x == 1` and `v + 1` for
`v: &i32` are errors, and the diagnostic tells the user to write `*v`.

The prelude's blanket impls are the only operator impls a reference type has.
An impl of an operator trait for `&T`, `&mut T` or `Shared<T>` written anywhere
else is an error, since it would give a reference an operator its referent does
not answer. `impl Eq<Tag> for &Item` is one; the impl goes on `Item`, and the
caller writes `*r == tag`.

An ordered collection keyed by a reference reads its keys through the
reference. Nothing stops a write to a key the collection holds, and such a write
misorders the collection. This holds for a `&T` key and a `Shared<T>` key
alike.

### `==` does not span two types

The impls and the supertrait listed in [Context](#context) are removed. The
standard library's `==` then compares two values of one type, for `String` as
for every other type.

| Expression                        | Under this WEP                          |
| --------------------------------- | --------------------------------------- |
| `k == "a"`, `k: &String`          | error: write `*k == "a"`                |
| `r == t`, `r: &String`            | error: write `*r == t`                  |
| `view == s`, `view: StrSlice`     | error: write `view == s.as_str_slice()` |
| `part == "ana"`, `part: StrSlice` | accepted, through the literal rule      |

Compatibility is not kept. Code relying on the removed impls stops compiling.

### A string literal is a `StrSlice` where one is expected

The standard library adds `impl From<String> for StrSlice`, which builds a view
of the whole string without copying it. The existing literal rule then applies
unchanged. [Literal Coercion as `From<Array<…>>`](./wep-2026-08-24-literal-from-array.md)
states it:

> A literal is implicitly converted to its target type through `From`. No other
> expression is implicitly converted.

A string literal is a literal, so `"ana"` against `StrSlice` is
`StrSlice::from("ana")`. A sequence literal, a key-value literal and `null`
reach their targets the same way.

Numeric literals keep their own typing for now. Moving them onto `From` too is
outside this WEP.

### String-literal patterns

A string-literal pattern is a literal at the scrutinee's type, as in an
expression. It matches through the scrutinee type's `Eq` against the literal
converted by the literal rule. A `String`, a `StrSlice` and a newtype over
either match one.

A type parameter bounded only by `AsStrSlice` no longer compares with a literal
or matches a string-literal pattern. Its body writes `s.as_str_slice() == "x"`
or `match s.as_str_slice() { "x" => … }`, which shows the read.

### Shared cells

A `Shared<T>` is a reference, and follows the same rule. It is read through
`*c`, `c.field`, `c.method()` and `c[i]`. A pair of cells has every operator
its referent has, so a cell is `Ord` where `T` is, and `c < d` compares what the
two hold. A cell paired with a value has no operator: `c == 1` is an error, and
`*c == 1` is written instead.

[Writable References](./wep-2026-11-27-writable-references.md) made a cell
neither `Ord` nor `Hash` "as a reference is neither". That reason is parity with
references, and it still holds: a reference is now `Ord` where its referent is,
so a cell is too. A reference is still not `Hash`, so a cell stays without it.

### Arguments

An argument is not dereferenced. A `&&String` passed where a `&String` is
expected stays an error. The diagnostic names the extra `&` to remove.

### Value parameters

A parameter taking a value still takes `*r` from a reference. The standard
library reduces this friction through its API: a lookup that only reads its key
takes a view or a reference, as `HashMap::get_str` does.

## Roadmap

1. Operators on reference pairs. Every operator the referent has is defined for
   `&T`, `&mut T` and `Shared<T>`, and a fixture states each one answering as
   the referent does. An operator impl for a reference type outside the
   prelude is an error, which `ref_equality_through_ref_impl.wado` and
   `ref_impl_per_pointee.wado` state after their rewrite. `spec-memory.md`
   states that a cell is `Ord` where `T` is, and `spec-standard-traits.md` the
   ordered-key precondition.
2. `impl From<String> for StrSlice`, string-literal patterns through the literal
   rule, and the removal of the cross-type impls and the `AsStrSlice: Eq<String>`
   supertrait. Every use in the standard library and the packages is rewritten,
   and so is every fixture that relied on them: `match_string_literal_text.wado`
   and `match_string_literal_impl_module.wado` give `Tag` a `From<String>` to
   keep matching a string-literal pattern.
   The specification states the new rule in `spec-standard-traits.md` (`Eq`,
   `AsStrSlice`), `spec-patterns.md` and `spec-traits.md`, and the cheatsheet
   follows.
3. The diagnostic for an argument with one `&` too many, stated by a fixture.

## Known gaps

- `Eq` keeps its `Rhs` parameter, so a type that is not a reference may still
  write `impl Eq<String> for Tag` and compare with another type. This WEP
  removes the standard library's cross-type `Eq` impls and every operator impl
  on a reference type outside the prelude. It does not decide whether `==` may
  span two types that are not references. `Ord` already compares one type only.
