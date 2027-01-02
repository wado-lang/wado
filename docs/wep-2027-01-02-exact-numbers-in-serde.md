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

## Decision

1. `NumberLiteral` is the exact number of serde's data model. A format reads and
   writes one.
2. A program makes one from text with `NumberLiteral::from_str`.
3. An `f64` is used for a number it holds, and a `NumberLiteral` for any other.

### `NumberLiteral::from_str`

It accepts what a JSON number is, and an `e` of either case, and answers the text
that the compiler would hold for that literal. Any other text is an `Err`, `inf`
and `nan` among them.

| Text     | Result    |
| -------- | --------- |
| `1.50`   | `1.50`    |
| `-12E+3` | `-12e+3`  |
| `007`    | `Err`     |
| `1_000`  | `Err`     |
| `0xFF`   | `Err`     |

So a `NumberLiteral` is always well formed, whoever made it. The name still fits:
it is the number as somebody wrote it down, in a source file or in a document.

`T::from(lit)` traps where `T` cannot hold the number, which suits a literal the
programmer wrote and not one a request carried. A program reads such a number
with `T::from_str(lit.as_str_slice())`, which answers an `Err`.

### Comparing two

`NumberLiteral` still has no `==` and no `<`, since `1.50` and `1.5` are two
texts and one number. It gains a method whose name says which it compares:

```wado
impl NumberLiteral {
    /// Orders two literals as the numbers they spell.
    pub fn cmp_value(&self, other: &NumberLiteral) -> Ordering { ... }
}
```

`core:value` and Jade both need it, and one implementation serves them.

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
        // Rounds to an f64 for `visit_f64`, and is an `Overflow` past its range.
    }
}
```

The two that a format implements have no default, so that no format rounds a
number without saying so. The visitor's default keeps a visitor that knows only
`f64` reading what it reads today.

`NumberLiteral` implements `Serialize` and `Deserialize` by hand, as a number. A
derived impl would write `{"text":"1.5"}`.

### When an `f64` holds a number

An `f64` holds the number that its shortest decimal spells. So `0.1` is held, and
`9007199254740993` is not, since the nearest `f64` is written
`9007199254740992`. Jade decides it so already.

A format asks this where the caller did not name a type: in `deserialize_any`,
and when writing to a format that has more than one form. The answer lives in one
function of the prelude.

### JSON

- `serialize_number` writes the text as it is. An integer past 2^53 is written
  bare, unlike an `i64`: a caller that holds a `NumberLiteral` asked for the
  number and not for what JavaScript reads.
- `deserialize_number` reads a bare number, or a string holding exactly one, as
  every number type does. It keeps the spelling.
- `deserialize_any` calls `visit_f64` where an `f64` holds the number, and
  `visit_number` for any other.
- Canonical JSON (RFC 8785) defines a number as an `f64`, so
  `to_bytes_canonical` refuses any other.

### CBOR

- `serialize_number` writes a whole number as an integer, or as a bignum past 64
  bits. It writes another number as a float where an `f64` holds it, and
  otherwise as a decimal fraction (tag 4). RFC 8949 § 6.2 asks for that order:
  "Decimal representation should only be used on the CBOR side if that is
  specified in a protocol."
- `deserialize_number` reads an integer, a bignum of any length, a float by its
  shortest decimal, and a decimal fraction. A NaN or an infinity is an `Err`.
- `deserialize_any` calls `visit_number` for a bignum past 128 bits and for a
  decimal fraction.
- A length of digits that only an attack would send is bounded by one constant,
  where the text is made.

### `Value`

`Value` gains a case, `Number(NumberLiteral)`, for a number that none of its
other cases holds. Two of that case are equal when `cmp_value` says so.

JSON read into a `Value` then loses nothing: `9007199254740993` is a `Number`,
and `1e400` is one in place of an error. Most numbers stay a `Float`, and cost
what they cost today.

### Jade

Jade's `Number` keeps its `f64`, and holds a `NumberLiteral` for any other
number in place of a decimal of its own. A `Document` or a `Schema` is then
written back with every number exact.

## Consequences

- A decimal type of any package is a JSON number by writing
  `s.serialize_number(&lit)` and reading `d.deserialize_number()`.
- A `match` over a `Value` that handles `Float` alone misses a large integer that
  it read rounded before. The compiler names the missing case where the `match`
  is exhaustive.
- A format written outside the standard library adds two methods.

## Roadmap

- [ ] `NumberLiteral::from_str` and `cmp_value`, and the function that says
  whether an `f64` holds a number.
- [ ] The three trait methods, in every format of the standard library.
- [ ] `Value::Number`, and `core:json`'s `deserialize_any`.
- [ ] CBOR's decimal fractions, and bignums past 128 bits.
- [ ] Jade's `Number` on `NumberLiteral`.
