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

A reference is read as its referent only where the syntax shows the read: `*r`,
and the postfix forms that name a part of the referent, `r.field`, `r.method()`
and `r[i]`. Nothing else reads through a reference, and no expression converts
implicitly except a literal (see [Literals](#a-string-literal-is-a-strslice-where-one-is-expected)).

### Operators

A pair of references has every operator its referent has, and answers what the
referents answer. `&x < &y` and `&x + &y` are accepted for `x: i32`. A generic
body such as `List<&X>::contains` needs `&X: Eq`, so references cannot simply
carry no operators.

A reference paired with a value has no operator. `&x == 1` and `v + 1` for
`v: &i32` are errors, and the diagnostic tells the user to write `*v`.

### `==` does not span two types

The impls and the supertrait listed in [Context](#context) are removed. `==`
compares two values of one type, for `String` as for every other type.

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

This replaces the rule of
[Writable References](./wep-2026-11-27-writable-references.md) that a cell is
not `Ord` because a reference is not. Its reason for leaving out `Hash` holds
for `Ord` as well: a write to a cell changes what a `TreeMap` ordered it by, so
a key holding a cell is not written while a map holds it. `Hash` is not an
operator, and a cell stays without it.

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
   the referent does. `spec-memory.md` states that a cell is `Ord` where `T` is.
2. `impl From<String> for StrSlice`, string-literal patterns through the literal
   rule, and the removal of the cross-type impls and the `AsStrSlice: Eq<String>`
   supertrait. Every use in the standard library and the packages is rewritten.
   The specification states the new rule in `spec-standard-traits.md` (`Eq`,
   `AsStrSlice`), `spec-patterns.md` and `spec-traits.md`, and the cheatsheet
   follows.
3. The diagnostic for an argument with one `&` too many, stated by a fixture.
