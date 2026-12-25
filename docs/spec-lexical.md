# Lexical Structure

Source text splits into tokens: whitespace, comments, the shebang and the data
section, identifiers, and keywords. Literal tokens are in
[Literals](./spec-literals.md), and operators in
[Operators](./spec-expressions.md#operators).

## Whitespace

Whitespace separates tokens and is otherwise ignored. It is ASCII only: space,
tab, LF, form feed (U+000C) and CR. Any other character outside a string,
character literal or comment is an error, the no-break space (U+00A0) and the
ideographic space (U+3000) among them.

## Line Breaks

A line ends at LF or at CRLF, as in Rust, so a file means the same with either
line ending. Inside a literal, a comment or the data section, a CRLF reads as
one LF: a string spanning two lines holds `"\n"` between them, and `#data`
holds no CR. `#line` counts a CRLF as one line break.

A CR that no LF follows is not a line break. Between tokens it is whitespace.
Inside a string, template, byte string or character literal it is an error,
since most editors do not show it; write `\r` instead. In a comment it is part
of the text, and it does not end the line of a `__DATA__` marker.

## Trailing Commas

A comma may follow the last entry of any comma-separated list that a token
closes: `)`, `]`, `}`, `>`, the `|` of a closure's parameters, or the `do` of a
handler installation. It adds no entry.

<!-- {"fixture":"spec_lexical_trailing_comma.wado"} -->

```wado
interface Counter { fn next() -> i32; }
interface Gauge { fn read() -> i32; }

struct Both { n: i32 }
impl Counter for Both { fn next(&mut self,) -> i32 { self.n += 1; resume self.n; } }
impl Gauge for Both { fn read(&mut self) -> i32 { resume self.n; } }

fn nested(lists: Option<List<i32,>>,) -> i32 {
    return match lists { Some(list,) => list.len(), _ => 0, };
}

fn count() -> i32 {
    let mut first = Both { n: 0 };
    let mut second = Both { n: 40 };
    return with
        Counter => &mut first,
        Gauge => &mut second,
    do { Counter::next() + Gauge::read() };
}

test {
    assert nested(Some([1, 2, 3,],)) == 3;
    assert count() == 41;
}
```

Three commas belong to no such list, so none may trail there: the one before
an `assert`'s message, the one before a `contract` clause's, and one in the
parentheses that group a type or an expression. `(i32,)` is an error, since a
tuple is written `[i32]`.

## Comments

<!-- {"fixture":"spec_lexical_comments.wado"} -->

```wado
//! Module doc comment

// Line comment (extends to end of line)

/* Block comment */

/*
 * Multi-line
 * block comment
 */

/// Doc comment
fn one() -> i32 {
    return /* a comment is whitespace */ 1;
}

test {
    assert one() == 1;
}
```

Block comments do not nest.

A doc comment is a line comment that documents code. Neither kind changes what
a program means.

- `///` documents the declaration that follows it: an item, or a field, case or
  method inside one. Consecutive `///` lines form one doc string. Attributes may
  stand between the doc comment and the declaration. A blank line or an
  ordinary comment right below the doc comment detaches it; one below an
  attribute does not.
- `//!` documents the module. The `//!` lines ahead of the first item form the
  module's doc string.
- `////` and longer runs of `/` are ordinary line comments.

A doc string is Markdown. Each line loses its `///` or `//!` marker and one
space after it, so a line holding only `///` is an empty line.

<!-- {"fixture":"spec_lexical_doc_comments.wado"} -->

```wado
//! Geometry helpers.

/// A point on the plane.
///
/// Both coordinates are in pixels.
#[wire(name_policy = "camelCase")]
pub struct Point {
    /// Distance from the left edge.
    x: i32,
    y: i32,
}

test {
    assert Point { x: 1, y: 2 }.x == 1;   // a doc comment changes nothing
}
```

Rationale: [WEP: Documentation Generation](./wep-2026-02-28-doc-command.md).

## Shebang

<!-- {"fixture":"spec_lexical_shebang.wado"} -->

```wado
#!/usr/bin/env -S wado run
export fn run() {
    assert #line == 3;   // the shebang is line 1
}
```

`#!` at position 0 is a shebang and is ignored. `#![` is an inner attribute, not a shebang.

## Data Section

A line holding only `__DATA__` separates the source code from the data section.
Everything after that line is raw text, not Wado code, and
[`#data`](./spec-literals.md#data) reads it. A module needs no data section.

<!-- {"fixture": "sub/location_submodule_helper.wado"} -->

```wado
pub fn show_data() with Stdout {
    println(#data);
}

__DATA__
SUBMODULE_DATA_MARKER
```

## Identifiers

An identifier is ASCII: `[a-zA-Z_][a-zA-Z0-9_]*`, except `_` alone.

<!-- {"fixture":"spec_lexical_identifiers.wado"} -->

```wado
let foo = 1;
let foo_bar = foo + 1;
let fooBar = foo_bar + 1;
let FooBar = fooBar + 1;
let FOO_BAR = FooBar + 1;
let _private = FOO_BAR + 1;
let name123 = _private + 1;
assert name123 == 7;
```

A non-ASCII character is an error, wherever it stands:

<!-- {"fixture":"spec_lexical_identifier_non_ascii_start.wado"} -->

```wado
let é = 1;    // Error: the first character must be ASCII
```

<!-- {"fixture":"spec_lexical_identifier_non_ascii_continue.wado"} -->

```wado
let café = 1;    // Error: `é` is not an ASCII letter, digit or `_`
```

Identifiers are case-sensitive.

## The Wildcard `_`

`_` alone is the wildcard, not an identifier. It leaves a value unbound: in a
pattern, as a parameter, and as a closure parameter. In a type it asks for
inference, `use _ from "…"` is a wildcard import, and `with _` is an effect
parameter. Since it binds nothing, there is nothing to read back:

<!-- {"fixture":"spec_lexical_underscore.wado"} -->

```wado
fn first(x: i32, _: i32) -> i32 {
    return x;
}

test {
    let _ = first(1, 2);
    let [a, _] = [3, 4];
    let pick = |_: i32| a;
    assert pick(5) == 3;
    assert match a { _ => true };
}
```

It cannot name anything: an item, a field, a variable to read, or a type:

<!-- {"fixture":"spec_lexical_underscore_not_a_name.wado"} -->

```wado
fn _() {}    // Error: `_` is not a name
```

A name that starts with `_` and goes on, such as `_private`, is an ordinary
identifier.

## Keywords

A keyword is not an identifier, so it cannot name a variable, parameter, item
or import:

```text
as        assert    async     break     const     continue  effect
else      enum      export    false     fn        for       global
if        impl      import    in        interface internal  let
loop      match     matches   move      mut       null      pub
resource  return    struct    trait     true      unchecked use
variant   vouched   while     with      world
```

A keyword may name a member: a struct field, a case of an `enum`, `variant` or
`flags`, an associated constant, or a method, trait methods and interface
operations included. A member is always written after `::` or `.`, or in its
declaration, so a keyword there is never read as one. Everywhere else a keyword
stays one, so a case named by a keyword is written `_::else` where a bare case
would do, and a field named by one is written `if: value` in a literal and
`if: pattern` in a destructuring, never as shorthand.

<!-- {"fixture":"keyword_member_names.wado"} -->

```wado
enum Branch { if, else }

variant Step { loop(i32), break }

fn taken(s: Step) -> i32 {
    return match s {
        Step::loop(n) => n,
        _::break => -1,
    };
}

test "a keyword names a case" {
    assert taken(Step::loop(4)) == 4;
    assert taken(Step::break) == -1;
    assert Branch::else matches { _::else };
}
```

## Contextual Keywords

The following keywords are contextual. Each acts as a keyword only in the
position listed:

| Keyword    | Keyword context                                     |
| ---------- | --------------------------------------------------- |
| `contract` | `contract cond` clause after a function signature   |
| `flags`    | `flags` declaration                                 |
| `type`     | `type` declaration                                  |
| `of`       | `for let <pattern> of <expr>`                       |
| `from`     | `use { ... } from "..."`                            |
| `test`     | `test "name" { ... }` block                         |
| `extends`  | `resource Child extends Parent`                     |
| `do`       | `with Effect => handler do { ... }`                 |
| `task`     | `task return expr;`                                 |
| `trap`     | `..trap` rest clause of an effect handler `impl`    |
| `forward`  | `..forward` rest clause of an effect handler `impl` |
| `resume`   | `resume expr;` in an effect handler                 |
| `yield`    | `yield expr;` in a projection                       |
| `self`     | a method's receiver: `&self`, `self.field`          |
| `Self`     | the implementing or declared type: `Self::Item`     |

Elsewhere each is an ordinary identifier: a variable, field, parameter, or type
name.

<!-- {"fixture":"spec_lexical_contextual_keywords.wado"} -->

```wado
// 'of' as a variable name
let of = 42;
assert of == 42;

// 'of' as a struct field
struct Item { of: i32 }
let item = Item { of: 10 };
assert item.of == 10;

// 'of' as a for-of binding
let arr: List<i32> = [1, 2, 3];
let mut sum = 0;
for let of of arr {
    sum += of;
}
assert sum == 6;
```

`resume` and `yield` are the exceptions. Each begins a statement
(`resume value;`, `yield place;`) wherever a statement can start, and is an
error wherever an expression can, so a name spelled so could never be read. A
variable, parameter, item or import may take neither, and a
[member](#keywords) may take either.

## Nesting Depth

An expression, a type or a pattern nests at most 256 levels deep, and deeper
source is an error. A level is a parenthesis, a block, a prefix operator, a type
argument, a sub-pattern, and so on. A template hole counts the levels of the
template around it.
