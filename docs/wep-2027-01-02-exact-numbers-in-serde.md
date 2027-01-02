# Exact Numbers in Serde

## Context

`core:serde` carries a number only as a Wado number type, the widest being
`i128`, `u128` and `f64`. JSON and CBOR both hold numbers that none of these is,
so a number is lost between the text and the program:

- A `Document` of Jade, the JSON Schema package, reads `1e400` and validates it
  exactly, and cannot be written back.
- `core:json` reads every number of a `Value` as an `f64`. So
  `9007199254740993` becomes `9007199254740992`, with no error.
- `core:cbor` refuses a big integer past 128 bits, and a decimal fraction
  (tag 4).
- A decimal type written outside the standard library cannot be a JSON number.
  It reads and writes a string.

[The Type of a Numeric Literal](./wep-2027-01-01-numeric-literal-types.md) gave
the prelude a type for a number of any width and precision, `NumberLiteral`,
which is its text. Only the compiler can make one.

### How others do it

- Go's `encoding/json` has `type Number string`, documented as "a JSON number
  literal". A decoder told to `UseNumber` reads one in place of a `float64`.
- Rust's `serde` has no such number in its data model. `serde_json` passes one as
  a struct with a private name under its `arbitrary_precision` feature, which
  only `serde_json` itself understands.
- Swift's `Codable` has none either, and Foundation's `JSONDecoder` long read a
  `Decimal` through a `Double`.

The last two show what leaving it out of the data model costs: each format and
each decimal type needs a private agreement.

Reading a number into a type that names itself, such as an `f64` or an `i32`,
loses nothing it did not ask to lose. That path stays as it is, and makes no
`NumberLiteral`. What is missing is a way to ask for all of the number.

## Decision

1. `NumberLiteral` is the exact number of serde's data model. A format reads and
   writes one.
2. A program makes one from text with `NumberLiteral::from_str`.
3. `Value` holds every number as one. What reads the value decides what type the
   number becomes.

### `NumberLiteral::from_str`

It accepts what a JSON number is, and an `e` of either case, and answers the text
that the compiler would hold for that literal. Any other text is an `Err`, `inf`
and `nan` among them.

| Text     | Result   |
| -------- | -------- |
| `1.50`   | `1.50`   |
| `-12E+3` | `-12e+3` |
| `007`    | `Err`    |
| `1_000`  | `Err`    |
| `0xFF`   | `Err`    |

An exponent of more than 18 digits is an `Err` too. Nobody writes one, and the
bound keeps every exponent computed from a number within an `i64`.

So a `NumberLiteral` is always well formed, whoever made it. The name still fits:
it is the number as somebody wrote it down, in a source file or in a document.

`T::from(lit)` traps where `T` cannot hold the number, which suits a literal the
programmer wrote and not one a request carried. A program reads such a number
with `T::from_str(lit.as_str_slice())`, which answers an `Err`.

### From a number

Every integer type converts with `From`, and every float type with `TryFrom`,
which is an `Err` for a NaN and an infinity. A float is spelled by its shortest
decimal, always with a point or an exponent: `1.0` is `1.0` and never `1`. So an
integer and a float stay apart.

### Comparing two

`NumberLiteral` still has no `==` and no `<`, since `1.50` and `1.5` are two
texts and one number. It gains a method whose name says which it compares:

```wado
impl NumberLiteral {
    /// Orders two literals as the numbers they spell.
    pub fn cmp_value(&self, other: &NumberLiteral) -> Ordering { ... }
}
```

`core:value` needs it, and Jade, the JSON Schema package, does too. So is
`to_exact_f64(&self) -> Option<f64>`, the `f64` whose shortest decimal is the
number, for a format or a package that keeps an `f64` where that loses nothing.

### The data model

```wado
trait Serializer {
    fn serialize_number(&mut self, v: &NumberLiteral) -> Result<(), SerializeError>;
}

trait Deserializer {
    fn deserialize_number(&mut self) -> Result<NumberLiteral, DeserializeError>;
}

trait Visitor {
    fn visit_number(&mut self, v: NumberLiteral) -> Result<Self::Value, DeserializeError> {
        // An integer goes to the integer visit that holds it. Any other rounds
        // for `visit_f64`, and is an `Overflow` past an f64's range.
    }
}
```

The two that a format implements have no default, so that no format rounds a
number without saying so. The visitor's default keeps a visitor that knows only
Wado's number types reading what it reads today, from a `Value` too.

`NumberLiteral` implements `Serialize` and `Deserialize` by hand, as a number. A
derived impl would write `{"text":"1.5"}`.

### JSON

- `serialize_number` writes the text as it is. An integer past 2^53 is written
  bare, unlike an `i64`: a caller that holds a `NumberLiteral` asked for the
  number and not for what JavaScript reads.
- `deserialize_number` reads a bare number, or a string holding exactly one, as
  every number type does. It keeps the spelling.
- `deserialize_any` calls `visit_number` for every number.
- Canonical JSON (RFC 8785) writes the `f64` nearest a number, so
  `to_bytes_canonical` rounds, and refuses only a number past the range. The RFC's
  own example writes `333333333.33333329` as `333333333.3333333`.

### CBOR

- `serialize_number` writes a number spelled with no point and no exponent as an
  integer, or as a bignum past 64 bits. It writes any other as the nearest `f64`,
  and refuses one past the range. RFC 8949 § 6.2 suggests so for JSON's fractions:
  "Decimal representation should only be used on the CBOR side if that is
  specified in a protocol."
- A caller whose protocol does specify it says so with
  `to_bytes(&v, _::Exact)`, and the same for `to_bytes_canonical`. The argument is
  an `enum Decimals { Rounded, Exact }`. An exact number is a float where an `f64`
  holds it, and otherwise a decimal fraction (tag 4). An `f64` holds the number
  that its shortest decimal spells. So `0.1` is held, and `0.10000000000000001` is
  not.
- The default loses digits of a `NumberLiteral` without an error. In return it is
  short, fast, and readable by a decoder without tag 4. A fraction that some C
  library printed with 17 digits, as in many JSON files, is otherwise a decimal
  fraction, though it came from an `f64`.
- The choice is an argument and not a type parameter, because a program can then
  take it from its configuration. Its cost is one branch for each fraction, next
  to reading the fraction's text.
- `deserialize_number` reads an integer, a bignum of any length, a float and a
  decimal fraction. A NaN or an infinity is an `Err`.
- `deserialize_any` calls `visit_number` for a bignum past 128 bits and for a
  decimal fraction. It visits any other number as it does today.
- One constant bounds the length of a bignum, whose digits cost more to compute
  than its bytes do to send.

### `Value`

`Value` has one case for a number, and one for what a float can be that no number
is:

```wado
pub variant Value {
    ...
    Number(NumberLiteral),
    NonFinite(NonFinite),
    ...
}

pub enum NonFinite { Nan, Infinity, NegInfinity }
```

They replace `Int`, `UInt`, `Int128`, `UInt128` and `Float`. Those five made one
number several values: `1` was a `Float` from JSON and an `Int` from CBOR, and
the two were unequal. Each reader of a `Value` had to know all five.

- Two `Number`s are equal when `cmp_value` says so, so `1`, `1.0` and `1e0` are
  equal. A `NonFinite` is equal to itself, a NaN included, as `==` on a float has
  it.
- A `Value` read from JSON and written back has every number as it was spelled,
  but for an `E`, which becomes `e`.
- `from_value` reads a `Number` into a number type by the rules by which
  `core:json` reads a JSON number.
- `NonFinite` keeps CBOR's NaN and infinities. JSON refuses to write one, as it
  does for an `f64`.
- A numeric literal is a `Value` by `From<NumberLiteral>`.

### Jade

Jade's `Number` keeps its `f64`, and holds a `NumberLiteral` for any number no
`f64` holds, in place of a decimal of its own. A `Document` or a `Schema` is then
written back with every number exact.

## Consequences

- A decimal type of any package is a JSON number by calling `serialize_number`
  and `deserialize_number`.
- Reading JSON into a `Value` and writing it back as JSON converts no number to binary
  and none to decimal. Arithmetic on a number of a `Value` converts it first, and
  reading CBOR into a `Value` spells each number in decimal.
- A program that matches `Int` or `Float` of a `Value` changes to `Number`.
- A format written outside the standard library adds two methods.

## Roadmap

- [x] `NumberLiteral::from_str`, `cmp_value`, and the conversions from the number
  types.
- [x] `serialize_number`, `deserialize_number` and `visit_number`, in every format
  of the standard library.
- [x] `Value::Number` and `Value::NonFinite`, with the cost measured on JSON and
  on CBOR.
- [x] CBOR's decimal fractions, and bignums past 128 bits.
- [x] Jade's `Number` on `NumberLiteral`.
