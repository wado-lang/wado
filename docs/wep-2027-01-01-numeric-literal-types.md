# WEP: The Type of a Numeric Literal

Status: not implemented yet.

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

### A numeric literal is its text

The prelude declares a type for each kind of numeric literal:

```wado
pub type IntLiteral = String;
pub type FloatLiteral = String;
```

The value is the text, so no type is too wide or too precise to read it. An
`f128` or a decimal type added later needs nothing from the literal.

| Written   | Type           | Text       |
| --------- | -------------- | ---------- |
| `1_000`   | `IntLiteral`   | `"1000"`   |
| `0xFF`    | `IntLiteral`   | `"255"`    |
| `-5`      | `IntLiteral`   | `"-5"`     |
| `1.50`    | `FloatLiteral` | `"1.50"`   |
| `1_000.5` | `FloatLiteral` | `"1000.5"` |

- An integer's text is decimal, and matches `-?(0|[1-9][0-9]*)`. `-0` keeps its
  sign, which a float target reads.
- A float's text is what was written, without its `_`. `1.50` and `1.5` stay
  apart, since a decimal type may tell them apart.
- A leading `-` is part of the literal.

A newtype holds no invariant, so `"abc" as IntLiteral` is admitted, and the
`from` that reads it traps. The form above is the clause the types carry once
they become [refined types](./wep-2026-10-25-refined-types.md).

### One conversion

> A numeric literal converts to the type `T` as `T::from(lit)`, whether or not
> the `from` is written.

`String`, `Array` and `null` literals follow this rule already. It replaces the
two rules numbers have, literal typing and the default type taken on the way to
`From`.

Every built-in number type converts from the literals it reads:

- Each integer type implements `From<IntLiteral>`.
- Each float type implements `From<IntLiteral>` and `From<FloatLiteral>`.

### A variable never takes a literal type

> No type variable is solved to `IntLiteral` or `FloatLiteral` by a literal.
> Where nothing else settles it, it is `i32` or `f64`.

This is the one rule numbers keep for themselves. Without it `let x = 42` would
be a text, and `x + 1` an error. Each of these follows from it:

| Written                                              | Settled         |
| ---------------------------------------------------- | --------------- |
| `let x = 42`                                         | `x` is an `i32` |
| `id(42)`, with `fn id<T>(x: T) -> T`                 | `T` is `i32`    |
| `W::from(42)`, with `impl<T: Display> From<T> for W` | `T` is `i32`    |

### The literal's own type comes first

A literal argument is passed at its own type where an impl takes that type.
Only where none does is it read as one of the types it converts to, and then
[Argument Selection](./wep-2026-12-26-argument-selection.md) decides as it does
for any argument.

| Call                                 | Impl                                  |
| ------------------------------------ | ------------------------------------- |
| `f64::from(1.5)`                     | `From<FloatLiteral>`, not `From<f32>` |
| `u64::from(3)`                       | `From<IntLiteral>`                    |
| `W::from(42)`, `W` with `From<i64>`  | `From<i64>`                           |
| the same, with `From<i32>` beside it | error: ambiguous                      |
| `let w: W = 42`                      | as `W::from(42)`, in both cases       |

This comes before the nearest link of a newtype chain is asked for. With
`type Meters = f64` and an `impl From<i64> for Meters`, `Meters::from(3)` is the
`From<IntLiteral>` inherited from `f64`, as `let m: Meters = 3` is. An author who
wants another reading writes `impl From<IntLiteral> for Meters`.

Where no impl takes the literal's own type, a tie is an error at a newtype as it
is at its base. `Pouch::pick(1)` above is as ambiguous as `Bag::pick(1)`.

The order has a price. Adding `From<IntLiteral>` to a type that has `From<i64>`
moves `T::from(3)` to the new impl with no diagnostic, which argument selection
promises never happens. Literals are the one exception. Without it `f64::from(1.5)`
could not choose among the floats that widen to `f64`.

### A number is converted at compile time

A literal that a built-in number type's own `from` converts, for that type or
for a newtype that inherits it, is a constant at every optimization level. A
literal out of the type's range is a compile error. This is part of the
language, not an optimization.

The compiler does not run the `from` to get there. It converts the text with
logic of its own, the one it types literals with today, so the rule adds no
compile time:

- Where the target is known at the literal, type checking converts it, and
  reports the range error there.
- Where the target is a type parameter, lowering converts it once the parameter
  is settled, by the same function.

Any other conversion, a newtype's own `impl From<IntLiteral>` included, is an
ordinary call of its `from`. The optimizer
may fold it. Nothing promises that it does, so at `-O0` the text is read at run
time, and a literal the type refuses traps.

### A literal in a pattern

A numeric literal in a pattern is converted to the scrutinee's type at compile
time, by the same conversion. The scrutinee is a built-in number type or a
newtype over one, and any other type is a compile error, as today. So a `match`
never calls a `from` that the program wrote.

### Two implementations, held together by a test

The compiler's conversion and the standard library's `from` must agree. They are
two implementations of one rule, which is accepted for the compile time it
saves. The library's reads the text with `from_str`, which the specification
already requires to round as a literal does. An integer's `from` reads `"-0"` as
zero at every width, since `let x: u32 = -0` holds and `u32::from_str("-0")` is an
`Err`.

A test gives one text to both and compares the results. The library's side takes
its text through `builtin::black_box`, so the optimizer cannot fold it and the
test means the same at every level. It covers:

- every value of `i8` and `u8`
- the smallest and the largest value of each other integer type, and the values
  beside them
- `-0` at every type
- for each float type, halfway cases, subnormals, and the values around the
  largest finite one
- texts out of range, which one side refuses to compile and the other traps on

### A float past its range does not parse

`from_str` on a float type is an `Err` where the text rounds past the largest
finite value, as an integer's is where the value does not fit. It answers an
infinity today, as Rust's does. An integer's `from_str`, a literal and
`core:json` all refuse what does not fit, so one rule now covers the four:
out of range is a failure.

`"inf"` still parses, so an infinity is there for whoever writes one. Text that
rounds to zero, as `1e-999` does, is a result of rounding and stays `Ok`. The
price is a difference from Rust, and from IEEE 754's default handling of an
overflow. `from_str_lenient` follows the same rule.

## Consequences

- `f64::from(1.5)`, `i64::from(3)`, `u8::from(3)` and `u16::from(300)` hold.
- `let w: W = 42` holds for a type with `From<i64>` alone, and is an error for
  one with both `From<i32>` and `From<i64>`, where it took the `i32` one.
- `core:value::Value` implements `From<IntLiteral>` and `From<FloatLiteral>`, so
  `let v: Value = 5_000_000_000` holds. Its `from` is an ordinary function of the
  library, and builds the first of `Int`, `UInt`, `Int128` and `UInt128` that
  holds the value. It traps where none does.
- A `T: From<IntLiteral>` bound lets a generic body write `let x: T = 0`.

## Roadmap

Each step writes its rules into the specification in the same change.

- [ ] The prelude has `IntLiteral` and `FloatLiteral`, and every built-in number
  type implements `From` for them. The agreement test passes.
- [ ] `from_str` and `from_str_lenient` on a float type are an `Err` past the
  type's range. Each caller that reads an infinity from them builds it itself,
  as Jade's `Number` does for a number past `f64`.
- [ ] `T::from(lit)` and `let x: T = lit` take one path, and the literal's own
  type comes first. The table in [Context](#tfromlit-and-let-x-t--lit-disagree)
  has one column.
- [ ] `core:value::Value` converts from the two literal types.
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
