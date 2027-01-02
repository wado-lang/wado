# Literals

A literal writes a value directly in the source: a boolean, `null`, a
character, a number, a string or byte string, a template string, a tuple, list
or object, or a compile-time value that starts with `#`. The types these values
have are in [Types](./spec-types.md).

## Primitive Literals

### Boolean Literals

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let active = true;
let disabled = false;
assert active && !disabled;
```

### Null Literal

`null` is the `None` of an `Option`:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let missing: Option<i32> = null;            // Same as None
let also_missing = Option::<i32>::None;

// Both are equivalent
assert missing == also_missing;
```

`null` is a keyword, while `None` is a case of the prelude's `Option`. A bare
`None` needs an expected type to say which `Option` it belongs to.

A `null` takes the `Option` its context expects. It also takes a newtype over an
`Option`, as any literal coerces to a newtype whose base takes it: with
`type Opt<T> = Option<T>`, `let a: Opt<i64> = null` holds, and so does
`a == null`. With no context its type is `Option<!>`, the `Option` with no
`Some`. A `null` is never any other type, so `let x: i32 = null` is a type
error.

`Option<!>` is a value of every `Option<T>`. Like an integer literal, a `null` answers a type parameter last, so a sibling argument decides which `Option` it is. A `let` settles its type at once, as it does an integer literal's:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
fn pair<T>(a: T, b: T) -> T { return a; }

test {
    let p = pair(null, Option::Some(1));    // Option<i32>
    let x = null;                           // Option<!>
    assert p == null && x matches { null };
}
```

A value whose type holds an `Option<!>`, in a tuple, a struct, a payload or a
list, goes wherever the same type with an `Option<T>` there is expected, and is
rebuilt as that type. One lent by `&` is the place itself, which is not
rebuilt, so it is not lent where the wider type is expected. An `if`, a `match` or a
labeled block whose every branch is a `null` is an `Option<!>`, as `x` is.

So `x` takes no `Some`:

<!-- {"fixture":"spec_literals_null_assign.wado"} -->

```wado
let mut x = null;
x = Option::Some(1);                 // Error: expected Option<!>
```

And a pattern that asks for one never matches:

<!-- {"fixture":"spec_literals_null_some.wado"} -->

```wado
let x = null;
if let Some(v) = x { }               // Error: unreachable, no Option<!> is a Some
```

`Option<!>` is also what a type converts from to accept `null` where an `Option` is not expected, which is how `core:value::Value` takes JSON's `null` in a literal:

<!-- {"fixture":"spec_literals_null_value.wado"} -->

```wado
impl From<Option<!>> for Value {
    fn from(value: Option<!>) -> Value {
        return Value::Null;
    }
}

test {
    let doc: Value = { name: "Alice", nickname: null };
    assert doc matches { Object(fields) && fields["nickname"] matches { _::Null } };
}
```

### Character Literals

Character literals use single quotes and represent a Unicode scalar value. `char` is a distinct type with Unicode semantics, not an integer, just as `String` is not `List<u8>`:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let letter = 'A';
let digit = '9';
let unicode = '\u0041';  // Unicode escape (same as 'A')
let emoji = '😀';        // Direct Unicode character
let newline = '\n';
assert unicode == letter && digit as u32 == 57;
assert emoji as u32 == 0x1F600 && newline as u32 == 10;
```

A `\u` escape writes a scalar by its code point, one of the
[escape sequences](#escape-sequences) a character literal accepts:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let a = '\u0041';         // 'A' (BMP)
let smiley = '\u{1F600}'; // '😀' (non-BMP)
assert a == 'A' && smiley == '😀';
```

### Integer Literals

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let decimal = 42;
let negative = -17;
let with_separator = 1_000_000;    // Underscores for readability
let binary = 0b1010_1100;          // Binary
let octal = 0o755;                 // Octal
let hex = 0xFF_AA_BB;              // Hexadecimal
assert decimal + negative == 25 && with_separator == 1000000;
assert binary == 172 && octal == 493 && hex == 16755387;
```

#### Type coercion

When the target type is known from context (type annotation or function argument), integer literals coerce to any compatible integer type, including `i128`/`u128`:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
fn foo(n: i64) -> i64 { return n; }

test {
    let byte: i8 = 127;
    let long: i64 = 9_223_372_036_854_775_807;
    let unsigned: u32 = 4_294_967_295;
    let big: u128 = 1_000_000_000_000;
    assert foo(100) == 100;  // literal coerced to i64
    assert long == i64::MAX && unsigned == u32::MAX;
}
```

A cast types the literal as an annotation does (see
[Numeric Casts](./spec-expressions.md#numeric-casts)):

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let byte: i8 = 127 as i8;
let long: i64 = 9_223_372_036_854_775_807 as i64;
let unsigned: u32 = 4_294_967_295 as u32;
assert byte == i8::MAX && long == i64::MAX && unsigned == u32::MAX;
```

An expression built from literals alone, through unary `-` and `~` and the
arithmetic, bitwise and shift operators, takes its type from its context the
same way. As an operand, it takes the type of the other operand:

<!-- {"fixture":"literal_coercion_through_operators.wado"} -->

```wado
let t: u32 = builtin::black_box(0xFFFF_FFFF as u32);
assert t & ~7 == 0xFFFF_FFF8;
assert t & (1 << 31) == 0x8000_0000;
```

#### Where a literal's context ends

A literal takes its type within the expression it is written in. That is the
slot it meets, the other arguments of each call its value reaches, and the type
expected of that call's result. A literal that a generic call's parameter
leaves open answers last among them, after the bounds of the call's other
parameters. For `fn f<A: Src<Item = B>, B>(a: A, b: B) -> B` with
`impl Src for i32 { type Item = i64; }`, `1` settles `A`, whose `Src::Item`
settles `B` before the second literal is typed:

<!-- {"fixture":"literal_default_settles_sibling_through_projection.wado"} -->

```wado
    let r = f(1, 5_000_000_000);
    let s: i64 = r;
    assert s == 5_000_000_000;
```

Where nothing in its expression answers it, the literal takes its default
there. A later statement does not retype it:

<!-- {"fixture":"error_literal_typed_by_its_own_statement.wado"} -->

```wado
    let b = put(none(), 5);   // `5` is an `i32` here
    assert take64(b) == 5;    // compile error: expected `Bx<i64>`, found `Bx<i32>`
```

#### Compile-time range checking

A literal's value must lie in its type's range: `[MIN, MAX]` for a signed type,
`[0, MAX]` for an unsigned one. This holds in every base, so a hex, octal or
binary literal is a number, not a bit pattern. A bit pattern is reinterpreted
by casting a value of the unsigned type:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let a: i8 = 127;                  // OK: max i8
let c: i8 = -128;                 // OK: min i8
let h = (0xFFFF_FFFF as u32) as i32;  // OK: a u32 value transmuted to i32
assert a == i8::MAX && c == i8::MIN && h == -1;
```

A value outside the range is an error in any base, annotated or cast:

<!-- {"fixture":"spec_literals_int_range.wado"} -->

```wado
let b: i8 = 128;                  // compile error: literal out of range for `i8`: 128
let d: u32 = -1;                  // compile error: literal out of range for `u32`: -1
let e: i8 = 0xFF;                 // compile error: literal out of range for `i8`: 0xFF
let g: i32 = 0xFFFF_FFFF;         // compile error: literal out of range for `i32`: 0xFFFF_FFFF
let i: u32 = 0x1_0000_0000;       // compile error: literal out of range for `u32`: 0x1_0000_0000
```

An integer literal cast to a float type converts by value, as the annotated
form does, and the same range check applies.

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let m = 340282350000000000000000000000000000000 as f32;  // OK
assert m == f32::MAX;
```

<!-- {"fixture":"spec_literals_int_to_f32_range.wado"} -->

```wado
let n = 400000000000000000000000000000000000000 as f32;  // compile error: literal out of range for `f32`
```

A literal that nothing coerces falls back to `i32`, and the same range check applies there. `-NUM` is checked as one literal, so it reaches the signed minimum.

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let j = 2147483647;               // OK: max i32
let l = -2147483648;              // OK: min i32
assert j == i32::MAX && l == i32::MIN;
```

<!-- {"fixture":"spec_literals_i32_fallback_range.wado"} -->

```wado
let k = 4294967296;               // compile error: literal out of range for `i32`: 4294967296
let m = -2147483649;              // compile error: literal out of range for `i32`: -2147483649
```

### Floating-Point Literals

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let pi = 3.14159;
let with_separator = 1_000_000.5;
let scientific = 6.022e23;         // 6.022 × 10²³
let negative_exp = 1.6e-19;        // 1.6 × 10⁻¹⁹
let explicit_positive = 2.5e+10;
assert with_separator == 1000000.5 && explicit_positive == 25000000000.0;
assert scientific == 602200000000000000000000.0 && negative_exp < 1e-18;
```

A decimal point has a digit on each side. `.5` and `5.` are not literals, so
write `0.5` and `5.0`:

<!-- {"fixture":"error_float_literal_leading_dot.wado"} -->

```wado
let half = .5;    // Error: write `0.5`
```

<!-- {"fixture":"error_float_literal_trailing_dot.wado"} -->

```wado
let five = 5.;    // Error: write `5.0`
```

A literal with a decimal point or an exponent falls back to `f64`. Where an
integer type is expected, a literal with an exponent and no decimal point is
that integer if its value is a whole number in the type's range:

<!-- {"fixture":"numeric_literal_exponent.wado"} -->

```wado
let big: i64 = 1e10;
assert big == 10_000_000_000;
```

<!-- {"fixture":"error_numeric_literal_exponent_fraction.wado"} -->

```wado
let n: i32 = 1e-1;           // compile error: `1e-1` is not a whole number
```

A cast does not change that fallback, so `1e3 as i64` converts the `f64`
`1000.0`, as in Rust:

<!-- {"fixture":"numeric_literal_exponent.wado"} -->

```wado
assert 1e3 as i64 == 1000;
assert 1e-1 as i32 == 0;
```

#### Type coercion

Floating-point literals coerce to `f32`, `f64`, `f16` or `bf16` when the target type is known:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let single: f32 = 3.14;
let double: f64 = 3.14159265358979;
let half: f16 = 0.5;
let weights: List<bf16> = [0.5, -1.25, 3.0];
assert f32::from(half) == 0.5 && f32::from(weights[1]) == -1.25;
```

A cast to `f32` or `f64` types the literal the same way:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let single: f32 = 3.14 as f32;
let double: f64 = 3.14159265358979 as f64;
assert single as f64 != double;
```

A literal is rounded once, from its decimal text to the nearest value of its
type, ties to even. One that rounds past the type's largest finite value is a
compile error, as an integer literal past its type's range is:

<!-- {"fixture":"spec_literals_float_range.wado"} -->

```wado
let x: f16 = 65520.0;             // compile error: literal out of range for `f16`: 65520.0
let y: f32 = 1e39;                // compile error: literal out of range for `f32`: 1e39
```

### Typing a Literal with `as`

A numeric literal has no suffix. `lit as T` gives it the type `T`, checked as
`let x: T = lit` checks it, with a leading `-` read as part of the literal. The
context does not retype the cast, and an operand beside it takes its type, as
it would beside any typed value:

<!-- {"fixture":"numeric_literal_cast.wado"} -->

```wado
let wide = 1 as i64 << 40;   // an i64: `1 << 40` alone is an i32
assert wide == 1_099_511_627_776;
```

<!-- {"fixture":"error_numeric_literal_cast_type.wado"} -->

```wado
let c = 1e40 as f32;         // compile error: literal out of range for `f32`: 1e40
let j: i128 = 3.5;           // compile error: cannot use float literal '3.5' as integer
let e: i64 = 1 as i32;       // compile error: expected 'i64', found 'i32'
let f: Meters = 1.0 as f64;  // compile error: expected 'Meters', found 'f64'
```

`as` binds tighter than every binary operator, so a cast literal needs
parentheses only where `<` would read as the start of type arguments, and as a
method receiver: `(2 as u8) < x`, `(1 as u64).to_string()`. The rationale is
[WEP: Numeric Literal Suffixes — Withdrawn](./wep-2026-10-01-numeric-literal-suffixes.md).

Letters written directly after a literal's digits are an error, with or
without an `_` before them. Where they name a numeric type the literal can be,
the error says to cast instead:

<!-- {"fixture":"error_numeric_literal_suffix.wado"} -->

```wado
let a = 255u8;               // compile error: a numeric literal takes no suffix: write `255 as u8`
```

<!-- {"fixture":"error_numeric_literal_suffix_unknown.wado"} -->

```wado
let a = 255_u9;              // compile error: invalid suffix `u9` on the numeric literal `255`
```

A decimal digit an octal or binary literal lacks is an invalid digit rather
than the start of letters:

<!-- {"fixture":"error_numeric_literal_radix_digit.wado"} -->

```wado
let a = 0b102;               // compile error: invalid digit `2` in a binary literal
```

### Digit Separators

An `_` in a numeric literal stands between two digits, one at a time, and
changes no value. In a hex literal `b` and `f` are digits, so `0x1_f32` is the
number `0x1F32`:

<!-- {"fixture":"numeric_literal_separator.wado"} -->

```wado
assert 1_000 == 1000;
assert 0xFF_FF == 65535;
assert 1_0.2_5 == 10.25;
assert 0x1_f32 == 0x1F32;
```

An `_` beside anything that is not a digit is an error: at either end, beside
another `_`, beside a radix prefix, a decimal point or an exponent:

<!-- {"fixture":"error_numeric_literal_separator.wado"} -->

```wado
let a = 1_;                  // compile error: an `_` in a numeric literal stands between two digits: `1_`
```

<!-- {"fixture":"error_numeric_literal_separator_prefix.wado"} -->

```wado
let a = 0x_FF;               // compile error: an `_` in a numeric literal stands between two digits: `0x_FF`
```

A decimal point continues a literal only before a digit, as in Rust, so `t.0._1`
reads the field `_1` of `t.0`:

<!-- {"fixture":"tuple_index_then_underscore_field.wado"} -->

```wado
struct S { _1: i32 }

test {
    let t = [S { _1: 3 }, 4];
    assert t.0._1 == 3;
}
```

### `NumberLiteral`

A numeric literal is a `NumberLiteral` where one is expected. It holds the
literal's text, so a type of any width or precision can read it:

- An integer written with no exponent is its value in decimal, whatever radix
  spelled it.
- Any other literal is its own spelling, without `_` and with a lowercase `e`.
  So `1`, `1.0` and `1.50` are three texts.
- A leading `-` is part of the text.

<!-- {"fixture":"number_literal_conversion.wado"} -->

```wado
assert text(0xFF) == "255" && text(0b101) == "5" && text(0o17) == "15";
```

<!-- {"fixture":"number_literal_conversion.wado"} -->

```wado
assert text(1.50) == "1.50" && text(1_000.5) == "1000.5" && text(-0.0) == "-0.0";
```

Arithmetic over literals, such as `1 + 2`, is a number and no `NumberLiteral`:

<!-- {"fixture":"error_number_literal_arithmetic.wado"} -->

```wado
let sum: NumberLiteral = 1 + 2;   // compile error: expected 'NumberLiteral', found 'i32'
```

Every built-in number type implements `From<NumberLiteral>`, and the result is
what the type makes of the literal itself. An integer type takes any whole
number, `1.0` included. The conversion traps on a value the type cannot hold: a
fraction at an integer, an integer out of range, or a float that rounds past the
largest finite value.

> Not yet implemented: `let x: i32 = 1.0` is a compile error, though `i32::from`
> takes a `NumberLiteral` of `1.0`.

A program makes one at run time from text or from a number:

- `NumberLiteral::from_str` takes JSON's number grammar, with an `e` of either
  case. `007`, `1_000`, `0xFF`, `inf`, and an exponent of more than 18 digits are
  an `Err`.
- Every integer type converts with `From`, as its decimal.
- Every float type converts with `TryFrom`, as its shortest decimal, which always
  has a point or an exponent: `1.0`. An `f16` or a `bf16` takes that of the `f32`
  it widens to. A NaN or an infinity is an `Err`.

It [serializes](./spec-serialization.md#serialized-shapes) as a number.

A `NumberLiteral` has no `Eq`, `Ord` or `Hash`. The texts `9` and `10`, or `1` and
`1.0`, compare as no number does. `a.cmp_value(&b)` compares the numbers:

<!-- {"fixture":"error_number_literal_comparison.wado"} -->

```wado
let a: NumberLiteral = 9;
let b: NumberLiteral = 10;
a < b;                       // compile error: operator `<` cannot be applied to type `NumberLiteral`
```

Rationale: [WEP: The Type of a Numeric Literal](./wep-2027-01-01-numeric-literal-types.md),
[WEP: Exact Numbers in Serde](./wep-2027-01-02-exact-numbers-in-serde.md).

## String Literals

A string literal is written in double quotes and has the type `String`:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let name = "Alice";           // Type: String
let path = "path/to/file.txt";
let escaped = "Line 1\nLine 2\tTabbed";
assert escaped.lines().count() == 2 && escaped.len() == 20;
```

A string or template string may span lines. Each line break in the source is
one newline (LF) in the value, whichever
[line ending](./spec-lexical.md#line-breaks) the file uses:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
test "multiline" {
    // Regular multiline string
    let poem = "Roses are red,
Violets are blue,
Wado is great,
And so are you!";

    // Multiline template string
    let name = "Alice";
    let message = `Dear ${name},

Welcome to Wado!

Best regards`;
    assert poem.lines().count() == 4;
    assert message == "Dear Alice,\n\nWelcome to Wado!\n\nBest regards";
}
```

Byte strings use a `b` prefix and create a constant `ByteList`, the byte-buffer
newtype over `List<u8>`:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let magic = b"\x89PNG\r\n";             // Type: ByteList
let raw: List<u8> = b"\x89PNG\r\n";     // Also OK: newtype literal coercion to the base
assert raw == [137, 80, 78, 71, 13, 10] && magic as List<u8> == raw;
```

Each source character and each escape contributes one byte. The source
characters must be ASCII. A `\xNN` escape (two hex digits) writes any byte. The
other escapes are a string's ([Escape Sequences](#escape-sequences)): `\'`,
`\"`, `\\`, `\/`, `\b`, `\f`, `\n`, `\r`, `\t` and `\0`, each writing its ASCII
byte. A Unicode escape (`\u{...}` or `\uHHHH`) is an error, since it denotes a
scalar, not a byte. [`#include_bytes`](#include_str-and-include_bytes) builds
the same `ByteList` from a file.

Like any literal, a byte string coerces to the base of its newtype, so it flows
into a `List<u8>` context, or one whose base is `List<u8>`, with no cast.

Byte literals are the single-byte analog: `b'x'` is one `u8`.

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
let a = b'A';              // u8
let hi = b'\xff';          // u8
let n: i32 = b'A';         // coerces like an integer literal
assert a == 65 && hi == 255 && n == 65;
```

A byte literal is an integer literal whose default type is `u8`, so it coerces
as any integer literal does. Its value is always in `0..=255`. Its content
follows a byte string's rule: one ASCII character or escape, with `\xNN` for
`0x80..=0xFF` and no `\u`. A char literal `'…'` writes a Unicode scalar.

### Raw Strings

A raw string is written between `#"` and `"#`. A backslash in it is itself: it
starts no escape, so no escape is an error there. Everything else, line breaks
included, is literal text, and `${` opens no interpolation. A raw string means
what the string that escapes each of its backslashes and quotes means, so it
goes wherever a string literal goes: a `use` path, an attribute argument, a
pattern. `b#"…"#` is a raw byte string, a `ByteList` whose source characters
must be ASCII.

The opener may carry more `#`s, and the closer is a quote followed by as many.
So the text may hold a quote, or a quote followed by fewer `#`s:

<!-- {"fixture":"raw_string_literal.wado"} -->

```wado
assert #"\d+\w\b"# == "\\d+\\w\\b";
assert #"C:\Users\${name}"# == "C:\\Users\\${name}";
assert #"\n"#.len() == 2;
assert #"trailing \"# == "trailing \\";
assert ##"a"b"#c"## == "a\"b\"#c";
```

A [raw template](#raw-template-strings) is the same with holes.

### Escape Sequences

Escape sequences are shared between character, string and template literals,
except where the table names one:

| Escape   | Character                   |
| -------- | --------------------------- |
| `\'`     | Single quote                |
| `\"`     | Double quote                |
| `` \` `` | Backtick (template only)    |
| `\\`     | Backslash                   |
| `\/`     | Forward slash               |
| `\b`     | Backspace                   |
| `\f`     | Form feed                   |
| `\n`     | Newline                     |
| `\r`     | Carriage return             |
| `\t`     | Tab                         |
| `\0`     | Null                        |
| `\$`     | Dollar sign (template only) |
| `\{`     | Left brace (template only)  |
| `\}`     | Right brace (template only) |
| `\uHHHH` | Unicode BMP (4 hex digits)  |
| `\u{H+}` | Unicode full range          |

A bare `{` or `}` in a template string needs no escape
([Template Strings](#template-strings)), but `\{` and `\}` are accepted. `\$`
writes a literal `$` before a `{`: `` `\${x}` `` renders the text `${x}`.

A backslash followed by anything else is an error. `\xNN` writes a byte, so only
a [byte string or byte literal](#string-literals) takes it:

<!-- {"fixture":"error_string_hex_escape.wado"} -->

```wado
let s = "\x41";    // Error: write `A`, or `b"\x41"` for a byte
```

A backslash before a line break is an error too. Wado has no line continuation,
so the line break cannot be escaped away:

<!-- {"fixture":"error_string_line_continuation.wado"} -->

```wado
let s = "one \
         two";
```

A character outside the Basic Multilingual Plane (U+10000 and above) is written
as a surrogate pair of `\uHHHH` escapes, or as one `\u{H+}`:

<!-- {"fixture":"spec_literals_primitives.wado"} -->

```wado
assert "\uD83D\uDE00" == "😀";   // Surrogate pair
assert "\u{1F600}" == "😀";      // Variable-length escape
```

A surrogate pair is one escape, so it writes one character in a character
literal too:

<!-- {"fixture":"char_surrogate_pair.wado"} -->

```wado
assert '\uD83D\uDE00' == '😀';
```

A surrogate on its own is not a Unicode scalar, so it is an error wherever it
stands: a high surrogate with no low surrogate after it, a low surrogate with no
high surrogate before it, and any surrogate written as `\u{H+}`:

<!-- {"fixture":"error_char_lone_high_surrogate.wado"} -->

```wado
let c = '\uD83D';
```

<!-- {"fixture":"error_string_lone_low_surrogate.wado"} -->

```wado
let s = "\uDE00";
```

## Template Strings

A template string is written in backticks. It is sugar for a call of the
`String::format` tag, so `` `x=${x}` `` means `` String::format`x=${x}` `` and
has the type `String` (see [Tagged Template Literals](#tagged-template-literals)).
It names the prelude's `String` even where an import takes the name `String`,
and in a module without the prelude.

`${expr}` interpolates the value of `expr`, and everything else is literal text.
A bare `{` or `}` is literal, so JSON-like content needs no escaping:

<!-- {"fixture":"spec_literals_format.wado"} -->

```wado
let name = "Alice";
let greeting = `Hello, ${name}!`;
let json = `{"key": "${name}"}`;
assert greeting == "Hello, Alice!" && json == "{\"key\": \"Alice\"}";

let pi = 3.14159;
let formatted = `Pi: ${pi:.2}`;
let p = Point { x: 10, y: 20 };
let debug = `${p:?}`;
assert formatted == "Pi: 3.14" && debug == "Point { x: 10, y: 20 }";
```

### Interpolation

An interpolation is `${expr}` or `${expr:spec}`. The expression may be any
expression, not only a name:

<!-- {"fixture":"spec_literals_format.wado"} -->

```wado
assert `${x + 1}` == "42";
assert `${x * 2:x}` == "52";
assert `${p.x + p.y}` == "30";
assert `${arr.len()}` == "3";
```

The specifier starts at the first `:` outside parentheses, brackets and braces.
A `::` is always a path separator, so `${foo::bar}` and `${foo::<T>}` hold only
an expression, while `${foo:x}` has the specifier `x`. The interpolation ends at
the `}` that closes its `${`. A `}` inside a string, a char, a nested template
or a comment does not close it.

Whitespace around the expression and around the specifier is ignored, so
`${ x : 5 }` reads as `${x:5}`.

### Raw Template Strings

A raw template is a template between `` #` `` and `` `# ``: a
[raw string](#raw-strings) with holes. A backslash in it is itself: it starts no
escape, so no escape is an error there. `${` still opens an interpolation, and
everything else, line breaks included, is literal text. A raw template means
what the template that escapes each of its backslashes and backticks means, so
it is a `String`, and a tag before it takes it as it takes any template.

The opener may carry more `#`s, and the closer is a backtick followed by as
many. So the text may hold a backtick, or a backtick followed by fewer `#`s:

<!-- {"fixture":"raw_template_literal.wado"} -->

```wado
assert #`\d+\w\b`# == "\\d+\\w\\b";
assert #`C:\Users\${name}`# == "C:\\Users\\Ann";
assert #`\n`#.len() == 2;
assert #`trailing \`# == "trailing \\";
assert ##`a`b`#c`## == "a`b`#c";
assert #`$ and {} and $x`# == "$ and {} and $x";
```

A literal `${` cannot be written in a raw template.

### Format Specifiers

```text
interpolation := '${' expression [ ':' spec ] '}'
spec          := [[fill] align] ['+'] ['#'] ['0'] [width] ['.' precision] [type]
align         := '<' | '^' | '>'
type          := 'b' | 'o' | 'x' | 'X' | 'e' | 'E' | 'f' | '?'
width         := digit+
precision     := digit+
```

Every part of `spec` is optional, but `spec` itself is not: a `:` must be
followed by one. `width` and `precision` must fit in an `i32`.

A character is a fill only when an alignment follows it. The fill may be any
character except `'`, `"`, `` ` ``, `{`, `}` and a `/` that opens a comment,
since the interpolation reads those as structure. Only `+` is a sign, so in
`${42:-<4}` the `-` is the fill, and it renders `42--`.

The grammar is closed. Anything it does not accept is a compile error, so a
printf-style `${x:08d}` is rejected rather than rendered as `${x:08}`:

| Input              | Error                                             |
| ------------------ | ------------------------------------------------- |
| `${x:}`            | empty format specifier                            |
| `${x:d}`           | unknown format specifier `d`                      |
| `${x:5x1}`         | unexpected `1` after the format specifier         |
| `${x:.}`           | expected digits after `.` in format specifier     |
| `${x:99999999999}` | format specifier width `99999999999` is too large |

### Format Types

The type character selects the trait the value renders through. A value whose
type does not implement that trait is a compile error.

| Type   | Trait      | Applies to             | Example                   |
| ------ | ---------- | ---------------------- | ------------------------- |
| (none) | `Display`  | types with an impl     | `${42}` → `42`            |
| `f`    | `Display`  | types with an impl     | `${3.14159:.2f}` → `3.14` |
| `?`    | `Inspect`  | every type             | `${"a":?}` → `"a"`        |
| `b`    | `Binary`   | integers               | `${42:b}` → `101010`      |
| `o`    | `Octal`    | integers               | `${42:o}` → `52`          |
| `x`    | `LowerHex` | integers               | `${42:x}` → `2a`          |
| `X`    | `UpperHex` | integers               | `${42:X}` → `2A`          |
| `e`    | `LowerExp` | integers, `f32`, `f64` | `${1200:e}` → `1.2e3`     |
| `E`    | `UpperExp` | integers, `f32`, `f64` | `${1200:E}` → `1.2E3`     |

`f` selects no trait of its own. `Display` already honours precision, so
`${x:.2f}` and `${x:.2}` render the same. Writing `f` only marks the format as a
float format for the reader. There is no adaptive `g` and no pointer `p`.

Which types implement `Display`, and the bound a hole of a generic type needs,
are stated in [Format Traits](./spec-traits.md#format-traits).

`b`, `o`, `x` and `X` render a negative signed integer as the two's complement
bit pattern of its own width: `${-1 as i32:x}` renders `ffffffff`.

`e` and `E` write one digit before the point. On an integer the mantissa drops
its trailing zeros (`${1200:e}` renders `1.2e3`). With a precision it carries
exactly that many decimal places, rounded half to even (`${1250:.1e}` renders
`1.2e3`, `${1350:.1e}` renders `1.4e3`). A carry moves the exponent up a decade:
`${99:.0e}` renders `1e2`.

### Width, Fill and Alignment

`width` is a minimum length, counted in characters, not bytes or display
columns. Padding uses the fill character, a space by default, and every type
aligns right by default. Centering puts the odd character of padding on the
right. A multi-byte fill pads by whole characters.

<!-- {"fixture":"spec_literals_format.wado"} -->

```wado
assert `${42:5}` == "   42";
assert `${42:<5}` == "42   ";
assert `${42:^5}` == " 42  ";
assert `${42:_>5}` == "___42";
assert `${"あい":>6}` == "    あい";  // two characters, six bytes
assert `${42:€>8}` == "€€€€€€42";
```

### Sign and Zero Padding

`+` writes a sign on a non-negative number. Without it only a negative number
carries one.

`0` is a flag, not a width digit, so `${x:0.2f}` is zero padding plus a
precision. Zeros go after the sign and after any radix prefix, and the flag wins
over an explicit fill and alignment:

<!-- {"fixture":"spec_literals_format.wado"} -->

```wado
assert `${42:+}` == "+42";
assert `${42:05}` == "00042";
assert `${-42:08}` == "-0000042";
assert `${-42:*<08}` == "-0000042";
assert `${42:#08x}` == "0x00002a";
assert `${-1200.0:012e}` == "-0000001.2e3";
```

### Alternate Form

`#` asks for the alternate form. It selects no trait: it sets a flag the
implementation reads, or ignores.

| Type     | Effect of `#`        | Example    | Output     |
| -------- | -------------------- | ---------- | ---------- |
| `x`, `X` | `0x` prefix          | `${42:#x}` | `0x2a`     |
| `b`      | `0b` prefix          | `${42:#b}` | `0b101010` |
| `o`      | `0o` prefix          | `${42:#o}` | `0o52`     |
| `?`      | indented, multi-line | `${p:#?}`  | multi-line |
| (none)   | up to the `Display`  | `${42:#}`  | `42`       |
| `e`, `E` | none                 | `${42:#e}` | `4.2e1`    |

`${x:#X}` prefixes `0x`, not `0X`. The flag chooses the prefix, and the type
character chooses the case of the digits.

A hand-written `Display` may branch on the flag. Every primitive's `Display`
ignores it.

### Precision

`precision` means something different for each kind of value:

| Value                          | Meaning                      | Example                               |
| ------------------------------ | ---------------------------- | ------------------------------------- |
| Float                          | decimal places               | `${3.14159:.2}` → `3.14`              |
| Integer or float under `e`/`E` | mantissa decimal places      | `${12345:.2e}` → `1.23e4`             |
| Integer otherwise              | ignored                      | `${42:.2}` → `42`                     |
| `String`, `StrSlice`           | maximum length in characters | `${"hello world":.5}` → `hello`       |
| `List`, `Array`, `Slice`       | maximum number of elements   | `${[1, 2, 3, 4, 5]:.3}` → `[1, 2, 3]` |

`Display` truncates silently. `Inspect` marks the cut: a string gets `...` after
its closing quote, and a sequence gets `, ...` in place of the dropped elements.
The marker does not count toward the precision.

<!-- {"fixture":"spec_literals_format.wado"} -->

```wado
let s = "hello world";
assert `${s:.5}` == "hello";
assert `${s:.5?}` == "\"hello\"...";
assert `${s:.20}` == "hello world";

let a: List<i32> = [1, 2, 3, 4, 5];
assert `${a:.3}` == "[1, 2, 3]";
assert `${a:.3?}` == "[1, 2, 3, ...]";
```

A container renders its elements with the same spec it was given, so precision
and width reach every element. A tuple or struct never caps its own arity, but
its string and sequence fields honour the precision, and `${a:6?}` pads each
element rather than the whole list. A tagged template value is such a container
for its holes. As in Rust, the `Inspect` of a string or a `char` ignores the
width, so `${"a":>5?}` renders `"a"`.

### The Formatter

Every format trait writes into a `Formatter`, which carries the parsed spec and
owns the string being built. It is in the prelude:

<!-- {"source": "wado-compiler/lib/core/prelude/format.wado"} -->

```wado
pub struct Formatter {
    /// Fill character for padding (default: ' ')
    #[compiler_item("formatter_fill")]
    pub fill: char,
    /// Text alignment mode
    #[compiler_item("formatter_align")]
    pub align: Alignment,
    /// Whether to always show `+` sign for positive numbers
    #[compiler_item("formatter_sign_plus")]
    pub sign_plus: bool,
    /// Whether the spec asked for the alternate form (`#` flag): a radix
    /// prefix, or the indented multi-line `Inspect`.
    #[compiler_item("formatter_alternate")]
    pub alternate: bool,
    /// Whether to use zero-padding (`0` flag)
    #[compiler_item("formatter_zero_pad")]
    pub zero_pad: bool,
    /// Minimum field width in characters; `NO_WIDTH` for none
    #[compiler_item("formatter_width")]
    pub width: i32,
    /// Decimal places for floats; max rendered length for sequences (chars /
    /// elements). Negative values are the sentinels below.
    #[compiler_item("formatter_precision")]
    pub precision: i32,
    /// Current indentation level for the alternate (`#`) `Inspect`
    #[compiler_item("formatter_indent")]
    pub indent: i32,
    /// The text written so far
    #[compiler_item("formatter_buf")]
    pub buf: String,
}
```

The sentinels are associated constants:

<!-- {"source": "wado-compiler/lib/core/prelude/format.wado"} -->

```wado
/// No width given: every padding path is a no-op.
pub const NO_WIDTH: i32 = -1;
/// No precision given: sequence Inspect uses `DEFAULT_SEQ_LIMIT`, others ignore.
pub const PRECISION_DEFAULT: i32 = -2;
/// Render uncapped: sequence Inspect skips truncation.
pub const PRECISION_INFINITE: i32 = -1;
/// Default sequence Inspect cap: chars for `String`, elements for `List`.
pub const DEFAULT_SEQ_LIMIT: i32 = 256;
```

A spec that sets nothing gives what `Formatter::new` gives:

<!-- {"source": "wado-compiler/lib/core/prelude/format.wado"} -->

```wado
pub fn new(buf: String = String::new()) -> Formatter {
    return Formatter {
        fill: ' ',
        align: Alignment::Right,
        sign_plus: false,
        alternate: false,
        zero_pad: false,
        width: Formatter::NO_WIDTH,
        precision: Formatter::PRECISION_DEFAULT,
        indent: 0,
        buf,
    };
}
```

The format traits are `Display` (`${x}`), `Inspect` (`${x:?}`), `Binary`
(`b`), `Octal` (`o`), `LowerHex` (`x`), `UpperHex` (`X`), `LowerExp` (`e`)
and `UpperExp` (`E`). Each declares one method in this shape:

<!-- {"source": "wado-compiler/lib/core/prelude/traits.wado"} -->

```wado
pub affine trait Display with () {
    /// Formats the value and writes to the given formatter.
    fn fmt(&self, f: &mut Formatter);
}
```

Each method is named after its trait (`inspect`, `fmt_binary`, `fmt_octal`,
`fmt_lower_hex`, `fmt_upper_hex`, `fmt_lower_exp`, `fmt_upper_exp`), so a type
implementing several declares no overloads. Every format trait is `with ()`, so
rendering a value performs no effect.

An interpolation calls the one method its type character selects, on a
`Formatter` carrying its spec, and writes nothing around that call. A spec
reaches its own hole alone, and so does what an implementation changes on the
formatter. Padding, sign and truncation belong to the implementation, which
reads the public fields and writes through `f`. An implementation that writes its text with `f.write_str`
ignores the spec; one that hands its rendered text to `f.pad` honours width,
fill, alignment and zero padding.

<!-- {"fixture":"spec_literals_format.wado"} -->

```wado
struct Celsius { degrees: i32 }

impl Display for Celsius {
    fn fmt(&self, f: &mut Formatter) {
        f.pad(`${self.degrees}°C`);
    }
}

test {
    assert `${Celsius { degrees: 21 }:>8}` == "    21°C";
}
```

`Formatter::new()` builds a formatter with the default spec and no text, and
`Formatter::new(text)` one that writes after `text`. Its `buf` is the result.
`String::push_display(&value)` renders one `Display` value into a string in
place. The full method set is in [`core:prelude`](./stdlib-core-prelude.md).

`precision` holds three kinds of value:

| Value                     | Meaning                                                                        |
| ------------------------- | ------------------------------------------------------------------------------ |
| `>= 0`                    | the precision the spec wrote                                                   |
| `PRECISION_DEFAULT` (-2)  | none written; an `Inspect` of a string or sequence caps at `DEFAULT_SEQ_LIMIT` |
| `PRECISION_INFINITE` (-1) | uncapped; an `Inspect` of a string or sequence renders all of it               |

`.N` cannot write a negative number, so `PRECISION_INFINITE` is reachable only
by building a `Formatter` directly.

### Display Output

The prelude's `Display` impls render as follows. Plain enums and newtypes render
as [Format Traits](./spec-traits.md#format-traits) states.

- An integer renders in decimal.
- A float renders the shortest digits that read back as the same value, in
  positional notation and with no trailing `.0`: `${5.0}` renders `5`,
  `${3.14}` renders `3.14`. The special values render `NaN`, `inf` and `-inf`,
  and negative zero renders `-0`. `f16` and `bf16` render as their `f32` value.
- `bool` renders `true` or `false`, `char` the character itself, and `String`
  and `StrSlice` their text. `()` renders `()`.
- `List`, `Array` and `Slice` render `[a, b, c]`, each element in its `Inspect`
  form.
- A tuple renders `[a, b]`, each element in its `Display` form. A tuple has
  `Display` only when every element does.
- A range renders `start..<end` or `start..=end`, as written. A range has
  `Display` only when its bound type does.
- A closure or function value has no `Display`, as in Rust. `${f:?}` renders it.

### Inspect Output

`Inspect` is the debug form behind `${x:?}` and `${x:#?}`. Every type has it,
as [Derivation Policy](./spec-traits.md#derivation-policy) states. The prelude
implements it for the primitives, `String`, references, sequences, tuples and
the standard collections. A struct, variant, enum, flags or newtype derives it
from its shape, and a resource and a closure have a built-in one.

The output follows Wado's literal syntax where it has one:

| Type                     | Output                                    | Example                                     |
| ------------------------ | ----------------------------------------- | ------------------------------------------- |
| Integer                  | decimal                                   | `42`, `-7`                                  |
| `f32`, `f64`             | shortest round-trip digits, see below     | `3.14`, `5.0`, `inf`, `-0.0`                |
| `f16`, `bf16`            | exponent form of the `f32` value          | `1e0`                                       |
| `bool`                   | `true` / `false`                          | `true`                                      |
| `char`                   | quoted, escaped                           | `'A'`, `'\n'`                               |
| `String`, `StrSlice`     | quoted, escaped                           | `"say \"hi\""`                              |
| `()`                     | `()`                                      | `()`                                        |
| `v128`                   | its 16 bytes in hex, byte lane 0 first    | `v128(0x000102030405060708090a0b0c0d0e0f)`  |
| Struct                   | `Name { field: value, ... }`              | `Point { x: 10, y: 20 }`                    |
| Struct, generic          | `Name::<Args> { field: value, ... }`      | `Box::<i32> { value: 42 }`                  |
| Struct, no fields        | `Name {}`                                 | `Empty {}`                                  |
| Tuple                    | `[elem, ...]`                             | `[1, "a", true]`                            |
| `List`, `Array`, `Slice` | `[elem, ...]`                             | `[1, 2, 3]`                                 |
| `HashMap`, `TreeMap`     | `{key: value, ...}`                       | `{"a": 1, "b": 2}`                          |
| `HashSet`, `TreeSet`     | `{elem, ...}`                             | `{10, 20, 30}`                              |
| Enum                     | `Type::Case`                              | `Color::Red`                                |
| Variant                  | `Type::Case(payload)`, a unit case bare   | `Shape::Circle(5.0)`, `Option::<i32>::None` |
| Flags                    | set members joined by `\|`                | `Perms::Read \| Perms::Write`               |
| Flags, none set          | `Type::none()`                            | `Perms::none()`                             |
| Newtype                  | base value, then `as Name`                | `1.5 as Meters`                             |
| Tagged template value    | the template as written, holes inspected  | `` `n=${7:04}` ``                           |
| `&T`, `&mut T`           | `&` or `&mut`, then the referent          | `&42`, `&mut Point { x: 1, y: 2 }`          |
| Closure                  | its signature                             | `\|i32, i32\| -> i32`                       |
| Affine resource          | `Name#0x` and the handle in lowercase hex | `Widget#0xff`, `Stream<u8>#0x1f`            |

Rules the table does not carry:

- A float renders its shortest round-trip digits. A value with no fractional
  part keeps `.0`, and a value whose decimal exponent is below -4 or at least 16
  renders in exponent form (`1e300`). The special values render `NaN`, `inf`,
  `-inf` and `-0.0`.
- A string escapes `"`, `\`, newline, carriage return and tab as `\"`, `\\`,
  `\n`, `\r` and `\t`. Any other control character (below `0x20`, or `0x7F`)
  renders as `\u{HEX}` in lowercase hex. Every other character, non-ASCII
  included, renders as itself. A `char` escapes `'`, `\`, newline, carriage
  return and tab the same way.
- A generic type writes its type arguments wherever it writes its name, a
  default included, so the output names the instance. A struct or variant
  spells them as a turbofish, as its construction is spelled
  (`Option::<i32>::Some(42)`). A newtype and an affine resource spell them as
  a type (`1.5 as Wrapper<f64>`, `Stream<u8>#0x1f`). Each argument is written
  as source spells a type, with no module.
- A struct writes its fields in declaration order. A
  [`#[secret]`](./spec-attributes.md#secret) field is left out and `..`
  appended: `User { name: "Alice", .. }`, or `Name { .. }` when every field is
  secret.
- An enum, variant or flags case is always qualified by its type, as its
  construction is spelled. `Option` and `Result` are ordinary variants and get
  no short form.
- A newtype writes its base, then `as` and its own name, as the cast that
  builds it reads. A chain writes one link per newtype: `7 as A as B`. A
  closure, and flags with more than one case set, are parenthesized:
  `(|x: i32| x + 2) as F`, `(Perms::Read | Perms::Write) as P`. The base says so
  itself, in `inspect_as_operand`. Its default writes what `inspect` does, and
  an `impl Inspect` that writes an operator overrides it:
  <!-- {"fixture":"spec_literals_format.wado"} -->

  ```wado
  struct Sum { a: i32, b: i32 }
  type Total = Sum;

  impl Inspect for Sum {
      fn inspect(&self, f: &mut Formatter) {
          f.write_str(`${self.a} + ${self.b}`);
      }

      fn inspect_as_operand(&self, f: &mut Formatter) {
          f.write_str(`(${self:?})`);
      }
  }

  test "inspect as an operand" {
      let sum = Sum { a: 1, b: 2 };
      assert `${sum:?}` == "1 + 2";
      assert `${sum as Total:?}` == "(1 + 2) as Total";
  }
  ```

- An [extern handle](./spec-components.md#extern-handles) renders as the name
  of the resource its class names, whatever the static type says: `Element`. A
  class no resource in the
  [inheritance tree](./spec-components.md#resource-inheritance) owns keeps the
  static type's name, and so does the handle of a resource that declares no
  classes.
- A closure shows as it stands where it is written. Its signature holds the
  types inferred there, and under `#` it renders its source. In either, a type
  parameter of an enclosing generic keeps its name. A function used as a value
  renders as a closure that forwards to it.
  <!-- {"fixture":"spec_literals_format.wado"} -->

  ```wado
  fn double(n: i32) -> i32 {
      return n * 2;
  }

  fn shown<T>() -> [String, String] {
      let pair: fn(T) -> [T, i32] = |v| [v, 1];
      return [`${pair:?}`, `${pair:#?}`];
  }

  test "inspect of a closure" {
      assert shown::<bool>() == ["|T| -> [T, i32]", "|v| [v, 1]"];

      let f: fn(i32) -> i32 = double;
      assert `${f:#?}` == "|n: i32| double(n)";
  }
  ```

> Not yet implemented: no type argument is written, so `Option::<i32>::Some(42)`
> renders `Option::Some(42)`, as the example below still shows.

Under `#`, each composite writes one element, field or entry per line, indented
two spaces per level, each followed by a comma. An empty one stays on one line
(`[]`, `{}`), and a variant's payload goes on its own line:

<!-- {"fixture":"spec_literals_format.wado"} -->

```wado
let arr: List<i32> = [1, 2, 3];
assert `${arr:#?}` == "[\n  1,\n  2,\n  3,\n]";
assert `${Option::Some(42):#?}` == "Option::Some(\n  42,\n)";
assert `${Point { x: 1, y: 2 }:#?}` == "Point {\n  x: 1,\n  y: 2,\n}";
```

### Inspect Truncation

With no precision in the spec, `Inspect` of a string or a sequence caps it at
`Formatter::DEFAULT_SEQ_LIMIT`, 256 characters or elements, and marks the cut as
an explicit precision does, which keeps debug output readable. An explicit
precision replaces the cap. `Display` never applies it.

The cap covers `String`, `StrSlice`, `List`, `Array` and `Slice`. A sequence
that shows no element before the cut renders `[...]`, and the `#` form puts
`...` on a line of its own. A tuple, a struct, a map and a set are never
capped.

<!-- {"fixture":"spec_literals_format.wado"} -->

```wado
let long = "a".repeat(300);
assert `${long}`.len() == 300;
assert `${long:?}`.len() == 261;  // two quotes, 256 characters, and "..."
```

Rationale: [WEP: Template Format Specifiers](./wep-2026-01-17-template-format-specifiers.md),
[WEP: Format Traits](./wep-2026-02-01-format-traits.md),
[WEP: Inspect (Debug Output)](./wep-2026-02-21-inspect-debug-output.md).

## Tagged Template Literals

A path written directly before a template literal is a tag. The template then
denotes a call of that function on the template's holes, in their own types,
with the literal text around them, instead of a rendered `String`:

<!-- {"fixture":"spec_functions_tagged_template.wado"} -->

```wado
let q = sql`SELECT * FROM users WHERE id = ${id} AND name = ${user.name}`;
let s = #`${dir}\bin\run.exe`#;   // backslashes kept
assert q.query == "SELECT * FROM users WHERE id = ? AND name = ?";
assert s == "C:\\bin\\run.exe";
```

The tag is a function name or a static method path, with no whitespace before
the template's opening backtick or `#`. The template is a postfix on the path
and binds as a call does. Any other expression before a backtick, such as a
call result or a parenthesized expression, is a syntax error. A path naming a
variant case or a closure-typed binding is rejected as a tag. The literal is
lexed exactly as an untagged template, so every escape in a cooked template
must still be one the lexer knows even where the tag preserves it; a text full
of backslashes is written as a [raw template](#raw-template-strings) instead.

A tag is an ordinary function whose first parameter takes the template by value
and is bound by `ReflectTemplate`, the reflected kind of a template literal. The
template is the call's one written argument. Trailing parameters with defaults
are filled as in any call (see
[Default Arguments](./spec-functions.md#default-arguments)). A first parameter
of any other type, `&T` included, is reported as a tag error. Nothing on the
declaration marks a function as a tag.

Each template shape has an anonymous type of its own. The shape is the
template's delimiters and its holes, each a type and a specifier, so
`` tag`a=${a}` `` and `` tag`b: ${b}` `` are one type where `a` and `b` share
one, and one instantiation of the tag. A value of it holds each hole and the
literal text the site wrote. The type is unnameable and reached only through the
bound; a diagnostic and `Reflect::decl_name()` show it as its delimiters around
its holes, each spelled by its type and specifier, `` `${i32:04}` `` or
``#`${i32}`#``, cut at 50 characters with `...`.

`ReflectTemplate` is [sealed](./spec-reflection.md#sealed-traits), as the
whole family is. Its associated type `Holes` is the tuple of hole types, and
`Members` the tuple of hole handles `members()` returns. The tag walks the
holes with tuple `for-of`:

<!-- {"fixture":"spec_functions_tagged_template.wado"} -->

```wado
fn sql<T: ReflectTemplate<Holes = [..V]>, ..V: ToSqlParam>(t: T) -> SqlQuery {
    let mut query = "";
    let mut params: List<SqlParam> = [];
    for let h of ReflectTemplate::<T>::members() {
        query.push_str(h.lit(&t));              // literal text before this hole
        query.push_str("?");
        params.push(h.get(&t).to_sql_param());  // the value, storage shared
    }
    query.push_str(ReflectTemplate::<T>::tail(&t));
    return SqlQuery { query, params };
}

test "the tag sees each hole in its own type" {
    let q = sql`id = ${7} AND name = ${"ann"}`;
    assert q.params == [SqlParam::Int(7), SqlParam::Text("ann")];
}
```

A hole handle (`TemplateHole<T, V>`) answers `index()` (its position, from 0),
`lit(&t)` / `raw(&t)` (the preceding segment of `t`, escapes processed or
preserved; a raw template processes none, so both read its text as written),
`get(&t)` (a copy of the value, `V`), `get_ref(&t)` (the value
itself, lent as a `&V`), `spec()` (the specifier as written, or `None`), `has_spec()`, and
`fmt(&t, f)` (rendering the value through the trait its specifier selects, as
[Format Types](#format-types) states). A tag declaring `affine ..V` takes an
affine hole, and its handles offer no `get`, since a copy of an affine value
does not exist. `String::format` declares it.
`ReflectTemplate::<T>::tail(&t)` and `raw_tail(&t)` give the segment after the
last hole, and `hashes()` how many `#`s delimit the template on each end: 0
for a cooked template. A segment is a `StrSlice` over the template's own text,
so reading one copies nothing. `index()`, `spec()`, `has_spec()` and
`hashes()` are constants of the shape. A hole handle is minted only by
`members()`.

A template value inspects as the template it was written as: its delimiters,
each segment raw, and each hole as its value inspected, followed by its
specifier. `` `${t:?}` `` on `` id`n=${n:04}\n` `` with `n = 7` renders
`` `n=${7:04}\n` ``. `==` compares the text as written as well as the holes, so
the form shows the text: `` `a${n}` `` does not equal `` `\u{61}${n}` ``. The
delimiters are part of the shape, so `` `a${n}` `` and ``#`a${n}`#`` are two
types, and comparing them is a type error.

`members()` walks a pack, so `Holes` is bound either as one (`[..V]`) or as the
empty tuple (`[]`, for a tag that reads only `tail(&t)`). A concrete tuple
(`Holes = [List<i32>]`) is an error at the call. A bound on the pack
(`..V: ToSqlParam`) makes a hole whose type lacks it an error at the call,
naming that type.

A hole's specifier binds under any tag: a hole whose type lacks the trait it
selects ([Format Types](#format-types)) is an error, whether or not the tag
renders the hole.

A hole's type may mention a type parameter of the enclosing item. The shape is
then generic over that parameter, and each instantiation of the item
instantiates the tag with it. A bound the tag places on its pack is met only
through the bounds the item declares, as for any call.

Holes are evaluated once, left to right, before the tag runs. Each hole's value
is the one it had at its own position, so a later hole that writes to its
storage changes nothing the tag sees: `` String::format`${a} ${bump(&mut a)}` ``
renders `a` as it was before `bump` ran. A place whose type is affine is the
exception: it cannot be copied, so the tag reads it as it is once every hole has
run, and `` `${c:?} ${c.bump()}` `` renders `c` after the bump. A tag may
carry effects, which the caller declares as for any call, and return any type.

The `String::format` tag renders each hole through its specifier into one
buffer, and returns it. An untagged template is sugar for it (see
[Template Strings](#template-strings)), and a program may call it by name.

Rationale: [WEP: Tagged Template Literals](./wep-2026-01-10-tagged-template-literals.md).

## Tuple Literals

Bracket syntax `[...]` creates tuple values by default. This aligns with TypeScript conventions and JSON interoperability.

<!-- {"fixture":"spec_literals_tuples.wado"} -->

```wado
let pair = [1, "hello"];              // Type: [i32, String]
let triple = [42, "answer", true];    // Type: [i32, String, bool]
let single = [42];                    // Type: [i32] (1-tuple)
let empty_tuple: [] = [];             // Empty tuple (distinct from unit ())
let trailing = [1, 2, 3,];            // Trailing comma allowed
assert pair.1 == "hello" && triple.2 && single.0 == 42 && trailing.2 == 3;
```

The tuple type and its element access are in [Tuples](./spec-types.md#tuples).

### Value Spread

`..expr` inside a tuple literal splices the elements of the tuple `expr` into
it:

<!-- {"fixture":"spec_functions_type_packs.wado"} -->

```wado
let a = [1, "hello"];
let b = [..a, true];   // b: [i32, String, bool]
let c = [42, ..a];     // c: [i32, i32, String]
assert b == [1, "hello", true];
assert c == [42, 1, "hello"];
```

The elements are evaluated in source order, and a spread expression exactly once
in its turn:

<!-- {"fixture":"spec_functions_type_packs.wado"} -->

```wado
// make_pair() is called once, not twice
let t = [..make_pair(), 30];
assert PAIRS == 1;
assert t == [10, 20, 30];
```

A spread of a [type pack](./spec-functions.md#variadic-type-packs) value splices
however many elements the pack holds.

## List Literals

A bracket literal coerces to a `List` where the target type is known, as a
function parameter or a type annotation makes it. Elsewhere it is a tuple, and
`as List<T>` converts it.

<!-- {"fixture":"spec_literals_lists.wado"} -->

```wado
fn takes_list(a: List<i32>) -> i32 { return a.len(); }

test {
    let t = [1, 2, 3];                      // Tuple [i32, i32, i32]: no context
    let numbers = [1, 2, 3] as List<i32>;   // explicit conversion

    assert takes_list([1, 2, 3]) == 3;      // implicit coercion to the parameter type
    let explicit: List<i32> = [1, 2, 3];    // implicit coercion to the annotation
    assert numbers == explicit && t.2 == 3;
}
```

What a `List` offers once built is in [Lists](./spec-types.md#lists).

Rationale: [WEP: Tuple and List Literal Syntax](./wep-2026-01-15-tuple-and-array-literals.md).

## Object Literals

A `{ … }` literal lists members separated by commas. A member is `key: value`,
a shorthand `name` that stands for `name: name`, or a `..base` spread. A key is
an identifier, a keyword, or a string literal, so `{ "x": 1 }` writes the key
`{ x: 1 }` writes. Any other key is an error. A shorthand reads the variable of
its name, so that name must be one a variable can take: `{ true }` is an error.

<!-- {"fixture":"spec_literals_objects.wado"} -->

```wado
// Functional-update spread: seed from a base map, then override/add keys
let m2: HashMap<String, i32> = { ..map, "x": 99, "w": 40 };
assert m2["x"] == 99 && m2["y"] == 20 && m2["w"] == 40;
```

The type expected of the literal decides what it builds: a named struct
([Struct Construction](./spec-types.md#struct-construction)), a collection such
as a map ([Collection Literal Coercion](#collection-literal-coercion)), or, with
no type expected, an [anonymous struct](./spec-types.md#anonymous-structs).

Rationale: [WEP: JSON Literal Compatibility](./wep-2026-01-18-json-literal-compatibility.md).

## Collection Literal Coercion

Sequence literals `[e0, e1, ...]` and key-value literals `{ k: v, ... }` can be
coerced to any collection type through `From`. Coercing one materializes an
`Array`, which the target's `From<Array<…>>` impl builds from:

| Literal         | Materializes    | Impl the target writes                            |
| --------------- | --------------- | ------------------------------------------------- |
| `[e0, e1, ...]` | `Array<E>`      | `From<Array<T>> for List<T>`                      |
| `{ k: v, ... }` | `Array<[K, V]>` | `From<Array<[String, V]>> for HashMap<String, V>` |

This applies only where a coercion runs. The tuple and struct readings keep
their priority: with no target type `[1, 2, 3]` is still the tuple
`[i32, i32, i32]` (see [List Literals](#list-literals)), and `{ … }` against a
nominal struct with matching fields is still a struct literal.

A key-value literal is an array of pairs, so `[["a", 1]]` builds the same map
`{ a: 1 }` does. `Array<T>` itself needs no impl, since the array the coercion
materializes is already the result.

<!-- {"fixture":"spec_literals_lists.wado"} -->

```wado
use { HashMap } from "core:collections";

test {
    let arr: List<i32> = [1, 2, 3];
    let map: HashMap<String, i32> = { width: 1920, height: 1080 };
    assert arr.len() == 3 && map["height"] == 1080;
}
```

Making a user type literal-constructible is one ordinary impl:

<!-- {"fixture":"spec_literals_lists.wado"} -->

```wado
struct MyVec<T> { items: List<T> }

impl<T> From<Array<T>> for MyVec<T> {
    fn from(elements: Array<T>) -> MyVec<T> {
        return MyVec { items: List::<T>::from(elements) };
    }
}

test {
    let v: MyVec<i32> = [1, 2, 3];
    assert v.items.len() == 3;
}
```

### Impl Selection

The target's `From<Array<X>>` impls decide which literal form it accepts:

- `{ … }` considers only the impls whose `X` is a two-element tuple. A target
  with none is a compile error: it cannot be built from a key-value literal.
- `[ … ]` considers every `From<Array<X>>` impl. Where several match, the one
  whose `X` is not a two-element tuple wins.
- Several candidates left for one form are an ambiguity error at the literal.
  Writing `T::from(…)` out resolves it by ordinary overload resolution, with a
  turbofish where the target is generic (`List::<i32>::from(…)`).

`core:value::Value` accepts both forms, and each literal reads as JSON reads it:

| Literal      | `List<i32>`    | `HashMap<String, i32>` | `Value`                        |
| ------------ | -------------- | ---------------------- | ------------------------------ |
| `[1, 2]`     | accepted       | error: not pairs       | `Value::List`                  |
| `{a: 1}`     | error: no impl | accepted               | `Value::Object`                |
| `[["a", 1]]` | error          | accepted, as a map     | `Value::List` of `Value::List` |

The selected impl's `X` types every element, and every key and value. Where the
target's type arguments are still open, as in a generic callee's parameter, the
elements decide them.

Every key a key-value literal writes is a field name, so the selected impl's
key type must accept a `String`. A target that builds from another key type is
a compile error at the literal.

A newtype target is built through the first type on its newtype chain that has
an impl, and the result is cast to the newtype:

<!-- {"fixture":"spec_literals_lists.wado"} -->

```wado
type Scores = List<i32>;
let s: Scores = [90, 85];   // List::from, then `as Scores`
assert s[1] == 85;
```

### Implicit Conversion

A literal is implicitly converted to its target type through `From`. No other
expression is implicitly converted. A literal here is a number, string, char,
`bool`, `null` or byte literal, or a `[ … ]` or `{ … }` literal. A template
string, a variable and a call are not literals.

<!-- {"fixture":"spec_literals_lists.wado"} -->

```wado
let v: List<Value> = [1, "x"];   // OK: every element is a literal
assert v[0] == Value::Number(1) && v[1] matches { String(s) && s == "x" };
```

A variable is not a literal, so it is not converted:

<!-- {"fixture":"spec_literals_implicit_conversion.wado"} -->

```wado
let v: List<Value> = [a, b];     // Error: write [Value::from(a), Value::from(b)]
let w: List<i64> = [x];          // Error: no implicit widening of `x: i32`
```

Literal typing runs first, so `42` against `i64` is an `i64`, not an
`i64::from`. `From` applies only where literal typing cannot reach the target:
against `Value`, the `1` in `{ n: 1 }` takes its default type `i32` and then
converts through `Value::from`. An element that reaches no conversion is
reported with the rule that refused it: the element is not a literal, or the
slot's type has no `From` for the element's type.

A string literal converts the same way. The standard library's
`impl From<String> for StrSlice` views the whole string without copying it, so
`let v: StrSlice = "ana";` holds, and `part == "ana"` compares two `StrSlice`s.

A target that is a type parameter `T` converts through a `From<S>` bound on
`T`. The literal is typed as `S`, range-checked against `S`, and becomes
`T::from(literal)`. Of `T`'s `From` bounds, exactly one must have an `S` the
literal can be typed as; where several do, write `T::from(…)`. A `null` needs
`T: From<Option<!>>`, which every `Option<U>` meets.

> Not yet implemented: a literal at a type parameter is a type mismatch.

### `..base` Spread

A key-value literal may carry `..base` members, which merge through
`LiteralSpread`:

<!-- {"source": "wado-compiler/lib/core/prelude/traits.wado"} -->

```wado
pub trait LiteralSpread with () {
    fn spread_literal(&mut self, base: Self);
}
```

The members apply in source order and the last write wins. Each subexpression
is evaluated once, in source order. A spread may stand anywhere in the literal,
and there may be several. Each `base` must have the literal's target type.

<!-- {"fixture":"spec_literals_lists.wado"} -->

```wado
let base: HashMap<String, i32> = { a: 1, b: 2 };
let more: HashMap<String, i32> = { a: 9, d: 4 };
let m: HashMap<String, i32> = { ..base, ..more, c: 3 };   // a: 9, b: 2, c: 3, d: 4
assert m["a"] == 9 && m["b"] == 2 && m["c"] == 3 && m["d"] == 4;
```

These are compile errors:

- a target type without a `LiteralSpread` impl;
- `{ ..base }` with no other member, which only copies `base`;
- the same key written twice as an explicit member.

A sequence literal cannot carry a spread: `[..xs, 4]` is a
[tuple spread](#value-spread). The struct forms of `..base` are in
[Struct Construction](./spec-types.md#struct-construction) and
[Anonymous Structs](./spec-types.md#composition).

Rationale: [WEP: Literal Coercion as `From<Array<…>>`](./wep-2026-08-24-literal-from-array.md),
[WEP: Literal Spread (`..base`)](./wep-2026-07-03-literal-spread.md).

## Compile-Time Literals

A literal that starts with `#` takes its value when the program is compiled:
where it stands in the source, or what a file holds.

| Literal                  | Type       | Value                             |
| ------------------------ | ---------- | --------------------------------- |
| `#file`                  | `String`   | Current source file path          |
| `#line`                  | `i32`      | Current line number (1-indexed)   |
| `#function`              | `String`   | Name of the enclosing function    |
| `#data`                  | `String`   | The module's `__DATA__` section   |
| `#include_str("path")`   | `String`   | External file content as a string |
| `#include_bytes("path")` | `ByteList` | External file content as bytes    |

<!-- {"fixture":"spec_literals_location.wado"} -->

```wado
fn example() -> String {
    return `Error at ${#file}:${#line} in ${#function}`;
}

test {
    assert example().ends_with("spec_literals_location.wado:4 in example");
}
```

`#function` names the function without type arguments or signature:

| Context                 | `#function` value            |
| ----------------------- | ---------------------------- |
| Free function           | `my_function`                |
| Method                  | `Point::distance`            |
| Method of `Box<String>` | `Box::name`                  |
| Closure                 | `parent_function::{closure}` |
| Struct field default    | `Point`                      |
| Global initializer      | `GLOBAL_NAME`                |

Outside any function, `#function` names the item the literal is written in.

### `#data`

`#data` is the raw text of the module's
[data section](./spec-lexical.md#data-section). In a file with no `__DATA__`
section it is a compile error.

In a file whose `__DATA__` section is `{"test": {}}`:

<!-- {"fixture":"spec_literals_location.wado"} -->

```wado
let config = #data;  // contains the __DATA__ section text
assert config.starts_with("{\"test\": {}}");
```

### `#include_str` and `#include_bytes`

`#include_str("path")` is the content of a file as a `String`. A file that is
not valid UTF-8 is a compile error. `#include_bytes("path")` is the raw bytes as
a `ByteList`, with no UTF-8 check.

The argument is a parenthesized string literal. Any other expression is a
compile error. A path that starts with `./` or `../` resolves relative to the
source file containing the expression, as
[Module Path Validation](./spec-modules.md#module-path-validation) states for
every path literal. In a [remote module](./spec-modules.md#remote-modules) it
names the URL beside the module. A path of the form `"<specifier>/<path>"` names
a file a dependency exports, as an import does
([Exported Files](./spec-packages.md#exported-files)). Any other path is a
compile error, and so is a file that does not exist.

<!-- {"fixture":"spec_literals_location.wado"} -->

```wado
let template = #include_str("./testdata/hello.txt");
let icon: ByteList = #include_bytes("./testdata/binary.dat");
assert template == "Hello, World!\n" && icon.len() == 5;
```

The file is read once, at compile time, and its content is a constant. Changing the file after compilation does not change the compiled program. The content is inserted as data and never expanded, so a file may include itself: `#include_str` of its own path yields its own source text.

Rationale: [WEP: Compile-Time File Inclusion](./wep-2026-03-02-include-str.md).

### Embedded Data

`List::<T>::from_le_bytes(bytes)` reads `bytes` as little-endian `T`s, back to
back, for any `T: FromLeBytes`: the fixed-width integers, `f16`, `bf16`, `f32`
and `f64`. It panics when the byte count is not a whole number of `T`s.

`builtin::array_new_data::<T>(bytes)` reads the bytes the same way into an
`Array<T>`, for a caller building its own container. It is evaluated at compile
time only. So its argument must be a byte string literal or `#include_bytes`,
`T` must be a numeric primitive, and the byte count must be a whole number of
`T`s. Each is a compile error otherwise.

<!-- {"fixture":"spec_control_flow_embedded_data.wado"} -->

```wado
let weights = List::<f32>::from_le_bytes(#include_bytes("./sub/spec_control_flow_weights.bin"));
let bias = List::<bf16>::from_le_bytes(b"\x80\x3f\x00\x40");
let want: List<bf16> = [1.0, 2.0];
assert weights == [1.0, 2.0] && bias == want;
```

### Call-site evaluation in default arguments

A [default argument](./spec-functions.md#default-arguments) resolves its names where it is declared, as [Where a Default Resolves](./spec-functions.md#where-a-default-resolves) states. `#file`, `#line` and `#function` are the exception: they evaluate at the call site, so a defaulted location parameter reports the caller.

<!-- {"fixture":"spec_literals_location.wado"} -->

```wado
pub fn log(msg: String, file: String = #file, line: i32 = #line) -> i32 { return line; }

test {
    assert log("started") == #line; // file/line report this call, not where `log` is defined
}
```

Where a default's own call fills a default in turn (`fn outer(x = loc())`), every one of these literals reports the outermost call (`outer(...)`).

`#data`, `#include_str` and `#include_bytes` in a default read the file that wrote the default. A struct field default is not redirected either: its location literals report the file that declares the struct.
