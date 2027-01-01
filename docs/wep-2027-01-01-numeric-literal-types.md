# WEP: The Type of a Numeric Literal

Status: open. This states the problem. No answer is chosen yet.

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

### What an answer must keep

- `let x: T = lit` and `T::from(lit)` mean one conversion, and agree.
- Adding an impl never silently changes which one an existing call means, and
  nothing ranks one argument list above another
  ([Argument Selection](./wep-2026-12-26-argument-selection.md)). So a default
  type may complete a call but not choose an impl.
- No expression but a literal converts implicitly.
- A literal's range is checked at compile time, and a float literal is rounded
  once, from its decimal text.
- `{ n: 1 } as Value` builds a `Value`.

### How other languages answer

- Rust gives a literal a type variable, and the default type completes it last.
  `f64::from(1.5)` and `i64::from(3)` hold, while `u64::from(3)` asks for
  `From<i32>` and is an error.
- Swift gives each type a say, through `ExpressibleByIntegerLiteral`. Haskell
  does through `fromInteger`.
- Go and Zig give the literal a type of its own with arbitrary precision, an
  untyped constant and `comptime_int`.

## Known gaps

- Which type a numeric literal has, and how that type reaches the others.
