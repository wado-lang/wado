# WEP: The Type of a Numeric Literal

Status: in progress. The [roadmap](#roadmap) says what is built.

## Context

Every literal but a number has a type of its own, and reaches another type
through `From`:

| Literal  | Its type    | How it reaches another type |
| -------- | ----------- | --------------------------- |
| `"ana"`  | `String`    | `From<String>`              |
| `[1, 2]` | `Array<T>`  | `From<Array<T>>`            |
| `null`   | `Option<!>` | `From<Option<!>>`           |
| `42`     | none        | rules of its own            |

A number takes the type its context expects, or `i32` or `f64` where nothing is
expected. Where the context expects a type that is no number, it takes that
default first and converts through `From`
([Literal Coercion](./wep-2026-08-24-literal-from-array.md)).

### `T::from(lit)` and `let x: T = lit` disagree

Both convert one literal to one type. Each finds the impl by a rule of its own.
`let` takes the default type, and `from` selects among the impls the literal
could be passed to:

| `T`                                    | `let x: T = lit`       | `T::from(lit)`                  |
| -------------------------------------- | ---------------------- | ------------------------------- |
| `f64`, with `1.5`                      | `1.5`                  | ambiguous: `f32`, `f16`, `bf16` |
| `i64`, with `3`                        | `3`                    | ambiguous: six narrower types   |
| `u8`, with `3`                         | `3`                    | unknown function                |
| `u16`, with `300`                      | `300`                  | out of range for `u8`           |
| `type Meters = f64`, with `1.5`        | `1.5`                  | `1.5`                           |
| a struct with `From<i64>`, with `42`   | type mismatch          | `From<i64>`                     |
| a struct with `From<i32>` and `<i64>`  | `From<i32>`            | ambiguous                       |
| `core:value::Value`, with `1`          | `From<i32>`            | ambiguous: five number types    |
| `core:value::Value`, with `5000000000` | out of range for `i32` | ambiguous: five number types    |

A type converts to itself, yet `f64::from(1.5)` does not count `f64` among what
`1.5` could be.

A newtype converts from its base with no impl, which is what `Meters::from(1.5)`
does. Another static it inherits answers silently where its base's spelling is
an error:

```wado
struct Bag { size: i32 }
type Pouch = Bag;

trait Pick<A> with () { fn pick(x: A) -> i32; }
impl Pick<i32> for Bag { fn pick(_x: i32) -> i32 { return 32; } }
impl Pick<i64> for Bag { fn pick(_x: i64) -> i32 { return 64; } }

test {
    Pouch::pick(1);    // `Pick<i32>`
    Bag::pick(1);      // error: ambiguous
}
```

### How other languages answer

- Rust gives a literal a type variable, and the default type completes it last.
  `f64::from(1.5)` and `i64::from(3)` hold, while `u64::from(3)` asks for
  `From<i32>` and is an error.
- Swift gives each type a say, through `ExpressibleByIntegerLiteral`. Haskell
  does through `fromInteger`.
- Swift turns a float literal into a binary float before the type sees it, so
  Foundation's `Decimal` reads `3.133` as `3.132999999999999488`. For integers it
  later added `StaticBigInt`
  ([SE-0368](https://github.com/swiftlang/swift-evolution/blob/main/proposals/0368-staticbigint.md)),
  since a type wider than the standard library's could not take its own
  literals.
- Go and Zig give the literal a type of its own with arbitrary precision, an
  untyped constant and `comptime_int`.

## Decision

1. A numeric literal is a `NumberLiteral`, which holds its text.
2. It converts to the type `T` as `T::from(lit)`, whether or not the `from` is
   written.
3. Where `T` is known at the literal and a built-in number's own `from` converts
   it, the compiler does so there, and a failure is a compile error. Anywhere
   else it is an ordinary call, and a failure traps.
4. A literal never settles a type variable to `NumberLiteral`. Where nothing else
   settles one, a literal written with a `.` or an exponent is an `f64`, and any
   other an `i32`.

### A numeric literal is its text

The prelude declares one type for every numeric literal:

```wado
pub struct NumberLiteral {
    text: String,
}

impl NumberLiteral {
    pub fn as_str_slice(&self) -> StrSlice { ... }
}
```

The value is the text, so no type is too wide or too precise to read it. An
`f128` or a decimal type added later needs nothing from the literal.

| Written   | Text       |
| --------- | ---------- |
| `1_000`   | `"1000"`   |
| `0xFF`    | `"255"`    |
| `-5`      | `"-5"`     |
| `1.50`    | `"1.50"`   |
| `1e10`    | `"1e10"`   |
| `1_000.5` | `"1000.5"` |

- An integer written with no exponent is decimal text, and matches
  `-?(0|[1-9][0-9]*)`. `-0` keeps its sign, which a float target reads.
- Any other literal is the text as written, without its `_`. So `1`, `1.0` and
  `1.50` stay apart for a type that tells them apart.
- A leading `-` is part of the literal.
- Arithmetic over literals, such as `1 + 2`, is a number and no literal.

It is a `struct` because a newtype over `String` would let text and numbers mix.
A string literal takes any newtype over `String`, so `i32::from("abc")` would
compile. A newtype converts to its base, so `let s: String = 42` would too.

It derives no `Eq`, `Ord`, `Hash`, `Serialize` or `Deserialize`. The text `9`
sorts after `10`, and `1` differs from `1.0`, so a derived comparison would be
wrong about the numbers. Swift's `StaticBigInt` has none either.

There is one type and not one for integers and one for floats, because the
spelling does not say what a literal can be: `1e10` is a whole number. What a
literal can be is the target's to say.

### What converts

Every built-in number type implements `From<NumberLiteral>`. It fails where the
type cannot hold the value:

- An integer type takes a literal whose value is a whole number in its range. So
  `let big: i64 = 1e10` and `let x: i32 = 1.0` hold, and `let n: i32 = 1.5` is an
  error. Go reads a constant the same way.
- A float type rounds the text once, and fails past its largest finite value.

`lit as T` keeps its own rules, so `300.7 as u8` is still 255.

### Converting at the literal

The compiler does not run the `from` of a built-in number. It converts the text
with logic of its own, the one it types literals with today, so the rule adds no
compile time. The result is a constant at every optimization level. A newtype
that inherits the conversion is converted the same way.

| `T`                                                      | The conversion          |
| -------------------------------------------------------- | ----------------------- |
| a built-in number, or a newtype that inherits its `from` | a constant, or an error |
| a newtype with its own `impl From<NumberLiteral>`        | a call                  |
| any other type                                           | a call                  |
| a type parameter                                         | a call, per instance    |

- An instance of a generic body that settles `T` to a built-in number gets the
  constant in lowering, by the same function. One the type cannot hold traps. A
  compile error there would come and go with what calls the body.
- The optimizer may fold any other call. Nothing promises that it does, so at
  `-O0` the text is read at run time.
- A pattern admits only the literals converted at the literal, since a `match`
  calls no `from` that the program wrote. Any other scrutinee is a compile error.

### A variable never takes the literal's type

Without rule 4 `let x = 42` would be a text, and `x + 1` an error. Each of these
follows from it:

| Written                                              | Settled         |
| ---------------------------------------------------- | --------------- |
| `let x = 42`                                         | `x` is an `i32` |
| `id(42)`, with `fn id<T>(x: T) -> T`                 | `T` is `i32`    |
| `W::from(42)`, with `impl<T: Display> From<T> for W` | `T` is `i32`    |

### The literal's own type comes first

A literal argument is passed at its own type where an impl takes that type. Only
where none does is it read as one of the types it converts to, and then
[Argument Selection](./wep-2026-12-26-argument-selection.md) decides as it does
for any argument. The literal could be passed at a built-in number type where the
conversion succeeds.

| Call                                    | Impl                                   |
| --------------------------------------- | -------------------------------------- |
| `f64::from(1.5)`                        | `From<NumberLiteral>`, not `From<f32>` |
| `u64::from(3)`                          | `From<NumberLiteral>`                  |
| `W::from(42)`, `W` with `From<i64>`     | `From<i64>`                            |
| the same, with `From<i32>` beside it    | error: ambiguous                       |
| `let w: W = 42`                         | as `W::from(42)`, in both cases        |
| `take(1.5)`, at `Take<i32>` and `<f64>` | `Take<f64>`                            |
| `take(300)`, at `Take<u8>` and `<i64>`  | `Take<i64>`                            |

This comes before the nearest link of a newtype chain is asked for. With
`type Meters = f64` and an `impl From<i64> for Meters`, `Meters::from(3)` is the
`From<NumberLiteral>` inherited from `f64`, as `let m: Meters = 3` is. An author
who wants another reading writes `impl From<NumberLiteral> for Meters`.

Where no impl takes the literal's own type, a tie is an error at a newtype as it
is at its base. `Pouch::pick(1)` above is as ambiguous as `Bag::pick(1)`.

The order has a price. Adding `From<NumberLiteral>` to a type that has
`From<i64>` moves `T::from(3)` to the new impl with no diagnostic, which argument
selection promises never happens. Literals are the one exception. Without it
`f64::from(1.5)` could not choose among the floats that widen to `f64`.

### Two implementations, held together by a test

The compiler's conversion and the standard library's `from` must agree. They are
two implementations of one rule, which is accepted for the compile time it
saves. The library's reads a float with `from_str`, which the specification
already requires to round as a literal does.

A test gives one text to both and compares the results. The library's side takes
its text through `builtin::black_box`, so the optimizer cannot fold it and the
test means the same at every level. It covers:

- every value of `i8` and `u8`
- the smallest and the largest value of each other integer type, and the values
  beside them
- `-0` at every type, which is zero for an integer
- whole and fractional values written with a `.` or an exponent, at an integer
- for each float type, halfway cases, subnormals, and the values around the
  largest finite one
- texts the type cannot hold, which one side refuses to compile and the other
  traps on

### A float past its range does not parse

`from_str` on a float type is an `Err` where the text rounds past the largest
finite value, as an integer's is where the value does not fit. An integer's
`from_str`, a literal and `core:json` all refuse what does not fit, so one rule
covers the four: out of range is a failure.

`"inf"` still parses, so an infinity is there for whoever writes one. Text that
rounds to zero, as `1e-999` does, is a result of rounding and stays `Ok`. The
price is a difference from Rust, whose `from_str` answers an infinity, and from
IEEE 754's default handling of an overflow. `from_str_lenient` follows the same
rule.

## Consequences

- `f64::from(1.5)`, `i64::from(3)`, `u8::from(3)` and `u16::from(300)` hold.
- `let w: W = 42` holds for a type with `From<i64>` alone, and is an error for
  one with both `From<i32>` and `From<i64>`, where it took the `i32` one.
- `let x: i32 = 1.0` holds, where the decimal point alone made it an error.
- A literal beside an `i32` is read as an `i32`, so `i / 2.0` is an integer
  division, as it is in Go. An error there would be an exception to the one rule.
- An integer type a program defines cannot refuse `1.5` by its type. Its `from`
  refuses it at run time.
- `core:value::Value` implements `From<NumberLiteral>`, so
  `let v: Value = 5_000_000_000` holds. Its `from` is an ordinary function of the
  library, which
  [keeps the literal](./wep-2027-01-02-exact-numbers-in-serde.md#value) and never
  traps.
- A `T: From<NumberLiteral>` bound lets a generic body write `let x: T = 0`.

## Roadmap

Each step writes its rules into the specification in the same change.

- [x] The prelude has `NumberLiteral`, which a literal is where one is expected,
  and every built-in number type implements `From` for it. The agreement test
  passes. A written `T::from(lit)` still prefers an impl for a number, which
  converts the literal at compile time.
- [x] `from_str` and `from_str_lenient` on a float type are an `Err` past the
  type's range. Each caller that reads an infinity from them builds it itself,
  as Jade's `Number` does for a number past `f64`.
- [ ] `T::from(lit)` and `let x: T = lit` take one path, and the literal's own
  type comes first. The table in [Context](#tfromlit-and-let-x-t--lit-disagree)
  has one column. The compiler's conversion takes `1.0` at an integer, as the
  library's does.
- [x] `core:value::Value` converts from `NumberLiteral`. A literal written in a
  program reaches that impl with the step before this one.
- [ ] A literal at a type parameter converts through its bound, in lowering where
  the target is a number.

## Supersedes

Once the roadmap lands:

- [Literal Type Conversion Rules](./wep-2026-01-12-literal-type-conversion.md):
  how a literal reaches its type. Its defaults, its range check and its refusal
  of suffixes stay.
- [Literal Coercion](./wep-2026-08-24-literal-from-array.md): that a number is
  typed before `From` is asked, and takes its default type on the way.
- [Argument Selection](./wep-2026-12-26-argument-selection.md): that nothing
  ranks one argument list above another, for a literal's own type alone.
