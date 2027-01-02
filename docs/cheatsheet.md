# Wado Cheatsheet

Quick reference for Wado syntax.

## Shebang

```wado
#!/usr/bin/env -S wado run
```

## Comments

```wado
// Line comment
/* Block comment */

//! Module doc comment
/// Doc comment
```

## Imports

```wado
use { println, eprintln } from "core:cli";
use { Stdout, Stdout::{write_via_stream} } from "wasi:cli";
use utils from "./utils.wado";                // namespace import
use { foo as bar } from "./mod.wado";         // rename
pub use { foo, bar } from "./internal.wado";  // re-export
```

Modules may import each other. See
[the spec](./spec-modules.md#circular-imports).

A relative path stays in its package, in `#include_str` and a Kiln clause too.
Another package's file is named through a dependency, as `"acme:geo/a.txt"`. See
[the spec](./spec-modules.md#paths-stay-in-their-package).

A URL names a remote module. It is pinned by the digest of its content: the
`use` writes the pin, or the package's `wado.lock` records it on the first
read. See [the spec](./spec-modules.md#remote-modules).

```wado
use { greet } from "https://example.com/lib/greet.wado"
    with { integrity: "sha256:9ceb5c04…" };  // 64 hex digits in full

// A Kiln input may be a URL too; the pin covers what the generator reads.
use { Model } from "https://huggingface.co/<repo>/resolve/<sha>/model.onnx"
    with { generator: { module: "wado-lang:loam" } };
```

Namespace imports make all pub symbols from the source module directly available:

```wado
use geo from "./geo.wado";
let p = geo::Point::new(1, 2);      // access via namespace
impl geo::Show for Local { ... }    // and on either side of an impl head
fn shown<T: geo::Show>(t: &T) { ... }  // and in a bound
```

### Generated Imports

A `use` never looks at the extension. With `generator`, a generator reads the file (`.g4`, `.proto`, a Wado dialect, and so on); with `type` alone, it is a Wasm asset; otherwise it is Wado source. Name the generator as a `[build-dependencies]` entry or as a relative path. See [the spec](./spec-kiln.md) for the mechanism, [WEP: Gale](./wep-2026-03-02-gale.md) for the real-world usage.

```wado
use { Parser } from "./Calc.g4" with { // Gale parses ANTLR4 grammar files
    generator: {
        module: "wado-lang:gale",
    },
};
```

Code a generator writes may call a runtime library. Grog's does, so a package
lists `wado-lang:grog` under `[dependencies]` as well. See
[the spec](./spec-kiln.md#manifest).

```wado
use grog from "wado-lang:grog";
use { Account } from "./account.proto" with { generator: { module: "wado-lang:grog" } };

let bytes = grog::encode(&Account { id: 150 });       // [0x08, 0x96, 0x01]
let back = grog::decode::<Account, ByteList>(bytes)?;
```

### Wasm Imports

A `.wasm` / `.wat` asset is imported with `with { type: "wasm" | "wat" }`. The
compiler detects from the binary whether the file is a core module or a
Component Model component, so both use `type: "wasm"`. See [the spec](./spec-modules.md#wasm-module-and-component-imports).

```wado
// Core wasm / wat: each export becomes a free function.
use { sin, cos } from "./libm.wat" with { type: "wat" };
use { helper }   from "./mod.wasm" with { type: "wasm" };

// CM component: each exported interface becomes a Wado `interface`,
// called like a WASI method.
use { Compress, Decompress } from "./brotli.wasm" with { type: "wasm" };

let out = Compress::compress(bytes);

// The default interface, named after its package (`acme:geo/geo`, what a Wado
// library exports), also offers its functions by bare name, as source does.
use { area } from "./geo.wasm" with { type: "wasm" };

// Any interface by its full name; the version may go where only one is offered.
use { "acme:geo/geo@0.1.0" as Geo } from "./geo.wasm" with { type: "wasm" };
use { "wasi:cli/stdout" as Out } from "wasi:cli";
```

Wado↔CM type correspondence at the boundary is in [the spec](./spec-components.md#type-mapping-at-component-boundaries).

## Value Semantics

See [the spec](./spec-memory.md#value-semantics).

Wado uses Wasm GC for memory management. There are no lifetime annotations. Every type but a `Shared` has value semantics: a plain use is a copy, which the compiler elides where it can. `&x` and `&mut x` [lend](#lending) a value, and [`move x`](#affine-types) hands it over; neither ever copies.

## Literals

```wado
// Numbers
42              // integer literal (defaults to i32 without type context)
3.14            // float literal (defaults to f64 without type context)
1_000_000       // one `_` between two digits, for readability
0xFF            // hex
0b1010          // binary
0o755           // octal
1e10            // f64; where an integer is expected, a whole number in range

// `as` types a literal, range-checked as an annotation is; there is no suffix
255 as u8       // u8
-128 as i8      // i8
1.5 as f32      // f32
1 as i64 << 40  // `as` binds tighter than every binary operator
// let b = 255u8;       // Error: write `255 as u8`
// let c = 300 as u8;   // Error: out of range for `u8`
// let h = 0x1_f32;     // warns: the hex integer 0x1F32, not a float

// Numeric literal coercion
let x: i64 = 42;               // integer literal → i64
let y: u8 = 255;               // integer literal → u8
let z: u128 = 1_000_000_000;   // integer literal → u128
let f: f32 = 3.14;             // float literal → f32
fn foo(n: i64) { ... }
foo(100);                      // integer literal coerced to i64

// Strings
"Hello"         // String
`Hello, ${name}` // Template string
`{"key": ${v}}` // Braces are literal → {"key": <v>}
#`C:\Users\${name}`#  // Raw template: a backslash is itself, holes still open
##`a`#b`##       // More #s on both ends let the text hold a backtick
#"\d+$"#         // Raw string: no escapes and no holes; goes wherever "…" does
"Hello,
world!"         // Multi-line string

// Byte strings (b-prefix) → ByteList, ASCII + \xNN escapes (no \u)
b"\x89PNG\r\n"                 // ByteList [137, 80, 78, 71, 13, 10]
b#"\x"#                        // raw: ByteList [92, 120]
let raw: List<u8> = b"abc";    // newtype literal coercion to the base type

// Byte literal (b-prefix on a char) → u8, ASCII + \xNN escapes (no \u)
b'A'                           // 65 (coerces like an integer literal)
b'\xff'                        // 255

// Characters
'A'
'\n'
'\u0041'
'\u{1F600}'

// Booleans
true
false

// Null
null // the None of the Option (or newtype over one) its context expects; Option<!> with none

// Unit
()
```

## Semicolons

```wado
fn f() -> i32 {
    let x = 1;
    return x + 1        // the last statement may drop its `;`
}                       // (a value-returning fn still needs `return`)

let x = 1 let y = 2;    // Error: a newline does not separate (no ASI)
let z = 1;;             // OK: an empty statement, removed by `wado format`

let a = if c { 1; } else { 2; };  // 1 or 2 — a trailing `;` is not Rust's `()`
let u = if c { g(); () } else { () };  // write `()` to mean `()`
let b = { 1 };          // Error: a brace in value position is a struct literal
```

## Variables

```wado
let x = 42;             // immutable
let mut y = 0;          // mutable
let z: i64 = 100;       // with type annotation

// Same-scope shadowing (when RHS references the old value)
let x = x + 1;          // OK: derives from old x
let x = transform(x);   // OK: derives from old x
// let x = 2;           // Error: does not reference old x

// Any other binder taking a name that already reaches a known symbol warns
// (`shadowed_name`). `allow` on the binder, or on anything enclosing it (a
// function, an item, the module), waives it.
let println = 1;                                  // warns: shadows the function
#[allow(shadowed_name)] let eprintln = 1;         // deliberate, no warning
if let Some(x) = x { }                            // exempt: derives from old x
if let Some(x) = y { }                            // warns: derives from y
match x { Some(x) => ... }                        // warns: x means two things here
emit(w, &|w| w.line("…"));                        // exempt: a closure param over a local

// A variable or parameter nothing reads warns (`unused_variables`), and so
// does one only ever assigned to. A leading `_` keeps it on purpose. The
// parameters of a trait or interface method, or of an `export fn`, are exempt:
// the declaration or the component boundary names them.
let unread = 1;                                   // warns: never used
let _kept = 1;                                    // no warning
```

## Global Variables

See [the spec](./spec-expressions.md#global-variables).

```wado
global PI: f64 = 3.14159;           // immutable
global mut counter: i32 = 0;        // mutable
pub global VERSION: i32 = 1;        // accessible from other modules
global DOUBLED: i32 = 21 * 2;       // expressions allowed
global GREETING: String = `v${VERSION}`;  // template strings too

fn example() {
    println(`${PI}`);                // read global
    counter = counter + 1;          // write mutable global
}
```

An initializer cannot perform effects: calling a function that declares one, or
dispatching an operation, is a compile error. It may install its own handler,
whose body may then dispatch that handler's operations, and
`#[ambient(E, …)]` on the global admits the effects it lists. Whether an
initializer runs at all is unspecified; it runs at most once, before the first
read.

## Types

```wado
// Primitives
i8, i16, i32, i64         // signed integers
u8, u16, u32, u64         // unsigned integers
f32, f64                  // floats
char                      // a valid unicode scalar
bool

// wide integers (GC types, work like primitives)
i128, u128

// half precision: storage only, no arithmetic; `as` converts as for any float.
// Bits via `to_bits` / `from_bits`, values via `From` / `TryFrom` / `from_f32` /
// `from_f64`, text via `from_str` (each rounded once, as a literal is).
// A comparison answers as f32's does on the widened values (see `Ord` below).
f16, bf16
let w: List<bf16> = [0.5, -1.25];   // a float literal rounds once, ties to even

// Composites
String                  // UTF-8 string
List<T>                 // dynamic array
[T, U, V]               // tuple
Option<T>               // optional value
Result<T, E>            // result type

// Unit type
()

// Never type
!
```

### Newtype

Newtypes are distinct types that inherit methods/operators/traits from the base type, require explicit `as` cast, and have zero runtime cost.

A newtype does not carry an invariant of its own: `as` converts both ways for
free, so it admits exactly what its base admits. An invariant the base lacks
(UTF-8 bytes, non-empty, normalized) needs a `struct` with a private field and
a checked constructor.

See [the spec](./spec-types.md#newtype).

```wado
type Meters = f64;
type Kilometers = f64;

let m: Meters = 1000.0;       // literal coercion
let sum = m + m;              // OK: Meters + Meters -> Meters
// let bad = m + km;          // ERROR: cannot mix Meters and Kilometers
let raw: f64 = m as f64;      // explicit cast required

type Location = Point;
let loc: Location = { x: 0, y: 0 };  // literal coercion; or `Point { … } as Location`
loc.distance(&loc2);  // inherits Point methods, params expect &Location

type Scores = HashMap<String, i32>;
let scores = Scores::new();  // static methods too: no `new` to define, a Scores comes back

impl Location {
    fn name(&self) -> String { ... }  // newtype-specific method
}
```

### Tuples and Arrays

See the spec on [tuple literals](./spec-literals.md#tuple-literals) and [list literals](./spec-literals.md#list-literals).

```wado
// Tuples
let t = [1, "hello", true];   // [i32, String, bool]
let x = t.0;                  // dot notation
let y = t[1];                 // bracket notation (constant index only)
[a, b] = [b, a];              // destructuring assignment: the right side first, then each target

// Lists (requires explicit type context)
let a: List<i32> = [1, 2, 3];           // type annotation
let b = [1, 2, 3] as List<i32>;         // explicit cast
fn takes(arr: List<i32>) {}
takes([1, 2, 3]);                        // coercion to List

// List methods
let mut arr: List<i32> = [];
arr.push(1);                             // add element to end
let n = arr.len();                       // get length
let empty = arr.is_empty();              // check if empty
let first = arr[0];                      // index access (read)
arr[0] = 100;                            // index assignment (write, requires mut)

let names: List<String> = ["a", "b"];
names.contains_str(view);                // membership by text, copying nothing

// A loop over `&xs` or `&mut xs` is lent each element, and copies none
let mut ps: List<Point> = [Point { x: 1 }, Point { x: 2 }];
for let p of &mut ps { p.x += 10; }      // written in place
for let v of &mut arr { v *= 2; }        // an element of any type

// A slice shares the list's storage, and copies nothing. What it reads after a
// write to the list is unspecified, and warns (`stale_reference`)
let view = arr.slice(0, 2);
let kept = arr.slice(0, 2).to_list();    // copied out, so a write leaves it alone

// Sorting
let mut nums: List<i32> = [5, 3, 8, 1];
nums.sort();                               // in-place ascending sort (requires T: Ord)
let asc = nums.sorted();                   // returns new sorted array
nums.sort_by(&|a, b| { ... });             // sort with custom Ordering comparator
```

### Strings

`String` is a prelude type with a literal syntax.

```wado
// Template string literals (interpolation)
let name = "Alice";
let greeting = `Hello, ${name}!`;         // "Hello, Alice!"

// Float-to-string: shortest roundtrip representation (no trailing .0)
let s = `${5.0}`;                         // "5"
let s = `${3.14}`;                        // "3.14"

// Format specifiers (see docs/spec-literals.md#format-specifiers)
// ${expr:[[fill]align][sign][#][0][width][.precision]type}
let formatted = `${3.14159:.2}`;          // "3.14"   precision = decimal places
let hex = `${255:x}`;                     // "ff"     b / o / x / X on integers
let hex_alt = `${255:#x}`;                // "0xff"   # adds the radix prefix
let sci = `${1200:e}`;                    // "1.2e3"  e / E on integers and floats
let padded = `${42:*>5}`;                 // "***42"  width counts characters
let signed = `${42:+}`;                   // "+42"
let zeroed = `${-42:08}`;                 // "-0000042" zeros go after the sign
let capped = `${"hello world":.5}`;       // "hello"  precision = max characters

// Inspect (:?) — auto-derived debug outputs (see docs/spec-literals.md#inspect-output)
println(`${point:?}`);                    // "Point { x: 10, y: 20 }"
println(`${point:#?}`);                   // pretty-print with indentation (Inspect, alternate)
// `${point}` (Display) needs an `impl Display for Point`; use `${point:?}` for debug.

// String methods (mostly Rust compatible)
let n = s.len();                         // UTF8 byte length
let chars = s.chars().count();           // character count based on Unicode scalars

// Byte indices must sit on a character boundary, or substr_bytes/truncate panic.
// Round a byte budget down to one first; past len() it clamps to len().
let head = s.substr_bytes(0, s.floor_char_boundary(200));

// Removing a prefix or suffix: strip_* answers whether it was there,
// trim_* removes it once if it is and returns the text either way.
"a.md".strip_suffix(".md");      // Some("a"); None on "a.txt"
"a.md".trim_suffix(".md");       // "a"; "a.txt" stays "a.txt"

// String building
let mut builder = String::with_capacity(20);
let part: String = "Hello";
builder.push_str(part);
builder.push_str(", World!");

// Iterating over characters
for let c of "hello".chars() {
    println(`${c}`);
}
```

A `StrSlice` views part of a string without copying it. Its ends are always on
character boundaries, which is why it is a `struct` and not a newtype over
`ByteSlice`. `AsStrSlice` lets one signature take a `String` or a view of one.
It is Wado's answer to Rust's `AsRef<str>`. See
[the spec](./spec-types.md#string-views).

```wado
let v = "banana".as_str_slice();
let part = v.slice(1, 4);        // "ana"; panics off a character boundary
part.len();                      // 3, in bytes
part.to_string();                // copies out, here and only here
for let c of part.chars() { ... }

part == "ana";                   // a literal converts to a StrSlice, so `==` and
match part { "ana" => 1, _ => 0 };  // a match pattern compare two of one type
// `==` compares one type: `s.as_str_slice() == "x"` for S: AsStrSlice

fn byte_len<S: AsStrSlice>(s: S) -> i32 {
    return s.len();
}
byte_len("banana");              // a String or a StrSlice
```

Tagged templates (see [the spec](./spec-literals.md#tagged-template-literals)): a path written directly before the backtick calls that function on one value holding the template's holes, each in its own type, and the literal text around them.

```wado
fn sql<T: ReflectTemplate<Holes = [..V]>, ..V: ToParam>(t: T) -> Query {
    let mut text = "";
    let mut params: List<Param> = [];
    for let h of ReflectTemplate::<T>::members() {   // one unrolled step per hole
        text.push_str(h.lit(&t));                    // literal before the hole
        text.push_str("?");
        params.push(h.get(&t).to_param());           // the hole's value, typed
    }
    text.push_str(ReflectTemplate::<T>::tail(&t));   // literal after the last hole
    return Query { text, params };
}
let q = sql`SELECT * FROM users WHERE id = ${id} AND name = ${user.name}`;

// A hole handle also answers raw(&t) / get_ref(&t) / spec() / has_spec() /
// index(), and fmt(&t, f) renders through the trait the specifier selects.
// `${t:?}` on a template value renders it as written, backticks included.
String::format`x=${x:04}`  // what `x=${x:04}` is sugar for
```

### Structs

```wado
// Simple struct
struct Point {
    x: i32,
    y: i32,
}

// Generics
struct Pair<F, S> {
    first: F,
    second: S,
}

// Field visibility
pub struct Config {
    pub name: String,   // accessible from other modules
    secret: i32,        // private to this module
}

// Field defaults (omittable at construction) — see WEP: Default Arguments
struct ServerConfig { host: String, port: i32 = 8080, debug: bool = false }
let c = ServerConfig { host: "localhost" };  // port=8080, debug=false

// Construction
let p = Point { x: 10, y: 20 };
let b = Pair { first: 0, second: 1 };  // F and S are inferred as i32

// Turbofish, where the fields do not settle the parameters
let q = Pair::<i64, String> { first: 0, second: "one" };

// Functional update: `..base` (leading, single) fills unlisted fields from a
// same-type value; listed fields override, base is evaluated once, unchanged.
let p2 = Point { ..p, x: 99 };  // y from p, x replaced

// Shorthand
let x = 10;
let y = 20;
let p: Point = { x, y };

// Field access
let sum = p.x + p.y;

// Destructuring
let { x, y } = p;                        // unnamed
let Point { x, y } = p;                  // named
let { x: horizontal, y: vertical } = p;  // renaming
let { name, .. } = person;               // ignore remaining fields
let mut { x, y } = p;                    // mutable

// Recursive types
struct Node {
    value: i32,
    next: Option<Node>,
}

// Nested destructuring
let { start: { x: x1, y: y1 }, end: { x: x2, y: y2 } } = line;

// Destructuring in for-of
for let { x, y } of points {
    println(`${x}, ${y}`);
}
```

### Enums

Wado has three distinct type kinds for Component Model alignment: enums (no payload), variants (with payload), and flags (bitmask).

Enums are discriminated values without payloads:

```wado
enum Color {
    Red,
    Green,
    Blue,
}

let c = Color::Red;
let d: Color = Red; // bare only where the expected type supplies it; `let e = Red;` is an error
let f: Color = _::Red; // the same, and never a binding named `Red`

// Pattern matching: a bare name always binds, so a case takes `_::`, which
// leaves its type to the scrutinee's
let name = match c {
    _::Red => "red",
    _::Green => "green",
    _::Blue => "blue",
};
// match c { Red => … }   // Error: `Red` would bind, and match every value

// A keyword may name a member: a case, field, associated constant or method
enum Branch { if, else }
let b = Branch::else;           // `_::else` where a bare case would do

// A case may also be written under a qualifier: the scrutinee's type
// (`Color::Red`), `Self` inside an `impl`, any name on the scrutinee's newtype
// chain, or a namespace the type is reachable through (`hue::Red`). The name
// must be visible at the pattern, and only the prelude is visible without a
// `use`, so a qualifier naming an unimported type is an error.
```

### Variants

Variants are sum types with payloads (unlike enums which have no payloads). See [the spec](./spec-types.md#enums-variants-and-flags).

```wado
variant Shape {
    Circle(f64),           // radius
    Rectangle([f64, f64]), // width, height (tuple payload)
    Point,                 // no payload
}

// Generics
variant Maybe<T> {
    Just(T),
    Nothing,
}

// Option and Result are defined as variants in core:prelude
// pub variant Option<T> { None, Some(T) }
// pub variant Result<T, E> { Ok(T), Err(E) }

// Construction
let some_val = Option::Some(42);                         // type inferred
let none_val: Option<i32> = null;                        // Option::None
let ok_val: Result<i32, String> = Ok(42);                // bare: the annotation supplies the type
let err_val: Result<i32, String> = Result::Err("fail");

// Explicit turbofish (required when inference is insufficient), on the type or
// on the case as in Rust, but not on both. A payload-less case takes it too.
let opt = Option::<i32>::Some(42);
let res = Result::Ok::<i32, String>(42);
let none = Option::<i32>::None;

// Inside an impl, `Self::Case` names a case of the impl's own type, as in Rust.
impl<T> Maybe<T> {
    fn wrap(v: T) -> Maybe<T> { return Self::Just(v); }
}
```

`Option` and `Result` carry a deliberately small method set. `unwrap` and
`expect` take the value out, and `Result` adds `is_ok` / `is_err` /
`unwrap_err` / `expect_err`. These six transform it instead:

```wado
opt.unwrap_or(0)                  // the value, or the fallback
opt.map(&|v| v * 2)               // Option<U>; None passes through
opt.ok_or("missing")              // Result<T, E>; `?` cannot turn an Option into one

res.unwrap_or(0)                  // the Ok value, or the fallback
res.map(&|v| v * 2)               // Result<U, E>; an Err passes through
res.map_err(&|e| e.len())         // Result<T, F>; an Ok passes through
```

See Control Flow for pattern matching with `match`, `if let`, and `matches`.

### Flags

Flags are bitmask types where each member represents a single bit:

```wado
pub flags Perms {
    Read,     // bit 0 → value 1
    Write,    // bit 1 → value 2
    Execute,  // bit 2 → value 4
}

let rw = Perms::Read | Perms::Write;   // bitwise OR
let masked = rw & Perms::Read;         // bitwise AND
let toggled = rw ^ Perms::Read;        // bitwise XOR

let none = Perms::none();  // 0 (no bits set)
let all  = Perms::all();   // 7 (all bits set)

assert rw as u32 == 3;     // cast to/from u32
```

### Affine Types

A resource is move-only, and so is anything holding one: such a type is
declared `affine`. A value of it drops once, where its scope ends, unless it
moved. See [the spec](./spec-affine.md).

```wado
affine struct Conn { socket: TcpSocket, retries: i32 }

impl Drop for Conn {                    // optional; without it, fields drop in order
    fn drop(self) { debug_eprintln("closed"); }
}

let a = Conn { socket: move socket, retries: 0 };
let b = move a;                         // `a` is unusable now; `let b = a;` is an error
builtin::drop(move b);                  // drops here rather than at scope exit
(move conn).close();                    // a by-value `self` takes its receiver
let n = count(move names);              // a copyable value may be given away too

fn first<affine T>(xs: List<T>) -> Option<T> { ... }  // `affine T` admits one
let t = slot.take();                    // `Option::take` moves out through `&mut`
for let c of move conns { ... }         // consumes the list; `&conns` borrows it
match move opt { Some(c) => ..., null => ... }  // as `if let`; or `match &opt`
```

## Lending

`&` and `&mut` lend a place for as long as the syntax shows, and are no types.
See [the spec](./spec-memory.md#lending).

```wado
fn bump(n: &mut i32) {
    n += 1;                      // a lent name is the place itself: no `*`
}
fn bump_twice(n: &mut i32) {
    bump(&mut n);                // lent on, by a marker again
    bump(&mut n);
}
fn kept(p: &Point) -> Point {
    return p;                    // used plainly, it is copied
}

let mut x = 1;
bump(&mut x);                            // an argument
if let Some(n) = &mut opt { n += 1; }    // a scrutinee; an arm's names are lent
for let p of &mut points { p.x += 1; }   // what a loop walks
with Counter => &mut m do { ... }        // a handler
p.reset();                               // a receiver, with no marker

// Anywhere else is an error
let r = &x;                              // Error: as is a `return` of one
struct Holder { at: &Point }             // Error: hold the value, or a `Shared`
```

While a variable is lent by `&mut`, nothing else uses it, a part of it or what
holds it. While it is lent by `&`, nothing writes one of them.

```wado
add_to(&mut p, &p);                      // Error: one place, lent twice
add_to(&mut line.from, &line.to);        // two fields are apart
set(&mut x, x + 1);                      // `x + 1` is evaluated first
for let v of &xs { xs.push(v); }         // Error: `xs` is lent until the loop ends
```

### Projections

A function whose result is written `&T` or `&mut T` lends a place, and ends in
`yield` instead of `return`. See [the spec](./spec-functions.md#projections).

```wado
impl<T> Stack<T> {
    fn last_mut(&mut self) -> &mut T {
        yield &mut self.items[self.items.len() - 1];
        self.uses += 1;             // runs once the caller's use has ended
    }
}

stack.last_mut().count += 1;        // written in place
let top = stack.last_mut();         // a copy
bump(&mut stack.last_mut());        // lent on
```

### Shared Cells

A `Shared<T>` is a `struct` with one field, `value`, a copy of which is the same
object. The field is written through a `&` and without `mut`. See
[the spec](./spec-memory.md#shared-cells).

```wado
let hits = Shared::new(0);
let same = hits;               // a copy is the same cell
same.value += 1;               // no `mut` needed
assert hits.value == 1;
bump(&mut hits.value);         // lent as any field is

ref_eq(&hits, &same);          // true: the two are one cell; `ref_eq` takes cells alone
hits.value == same.value;      // cells have no `==`; what they hold does
`${hits:?}`;                   // "Shared(1)"
```

A cell and a `global` are reached from anywhere. While a place in one is lent, a
write that certainly reaches the place is an error, and one that may do so warns
([`lent_write`](./spec-diagnostics.md#the-lent_write-lint)).

A cell, and a type holding one, derives no `Eq`, `Ord`, `Hash` or `Serialize`.
It holds no affine value, and does not cross a component boundary.

## Operators

See the spec on [precedence](./spec-expressions.md#precedence) and [overloading](./spec-standard-traits.md#arithmetic-operator-traits).

```wado
// Arithmetic
+ - * / %

// Comparison (can be chained: a < b < c → (a < b) & (b < c); no short-circuit)
== != < <= > >=

// Logical
&& || !

// Bitwise
& | ^ ~ << >>

// Assignment
= += -= *= /= %= &= |= ^= <<= >>=

// Type cast: numeric casts follow Rust's `as`
x as f64                // a value converts; a literal is typed (see Literals)
300.7 as u8             // 255: float -> int truncates and saturates, NaN -> 0
0xFF as u8 as i8        // -1; `0xFF as i8` is a compile error
true as i32             // bool -> int: 1; nothing casts to bool
'A' as i32              // char -> i32: 65
97 as char              // 'a': only a u8 casts to char; else char::from_u32()
// Color::Red as i32    // compile error: ReflectEnum::<Color>::discriminant(&c)

// Range: exclusive and inclusive
..<  ..=

// Pattern testing (returns bool)
opt matches { Some(_) }
```

## Control Flow

```wado
// If / else if / else
if x > 0 {
    println("positive");
} else if x < 0 {
    println("negative");
} else {
    println("zero");
}

// If expression
let abs = if x < 0 { -x } else { x };

// If let pattern matching
if let Some(x) = opt {
    println(`Got: ${x}`);
}

// Let chains, as in Rust: `&&` joins `let`s and bools, left to right
if let Some(x) = a && x > 0 && let Some(y) = b { ... }   // x, y in scope
while n < 10 && let Some(v) = iter.next() { ... }
for let mut i = 0; i < xs.len() && let x = xs[i]; i += 1 { ... }
// if let Some(x) = a && p || q { }   // Error: parenthesize `(p || q)`

// Mutable pattern bindings
if let Some(mut x) = opt {
    x += 10;
}

// A lent scrutinee lends its parts to the arm
if let Some(x) = &mut opt {
    x += 10;                  // written in `opt`
}

// While
while i < 10 { i += 1; }

// While let
while let Some(x) = iter.next() { println(`${x}`); }

// Let else — refutable binding; else must diverge, bindings escape on a match.
let Some(x) = opt else { return; };
println(`${x}`);                            // x in scope here

// C-style for
for let mut i = 0; i < 10; i += 1 {
    println(`${i}`);
}

// For-of (an iterator, walked in place, or any IntoIterator type)
for let item of items {
    println(`${item}`);
}

// Range for-of
for let i of 0..<10 { println(`${i}`); }    // 0 to 9
for let i of 1..=10 { println(`${i}`); }    // 1 to 10
for let c of 'a'..='z' { print(`${c}`); }   // abcdefghijklmnopqrstuvwxyz

// Tuple for-of (compile-time expansion)
for let v of [42, "hello", true] {
    println(`${v}`);
}

// Infinite loop
loop {
    if done { break; }
    continue;
}

// A loop carries no label: `continue` takes none, and `break LABEL` names a
// labeled block. To leave a loop nest, see Labeled Blocks.

// Match expression
let result = match opt {
    Some(x) => x * 2,
    null => 0,                // the `None` of an `Option`; `_::None` too
};

// Match statement with "or" patterns
match color {
    _::Red | _::Blue => "cool",
    _::Green => "warm",
}

// Or patterns with bindings (all alternatives must bind the same names)
match expr {
    Num(n) | Neg(n) => use(n),
    _::Zero => 0,
}

// Or patterns in matches operator
if shape matches { Circle(_) | Square(_) } { ... }

// Note: matches bindings don't escape — use guard instead
// if opt matches { Some(x) } && x > 0 { ... }  // Error: x not in scope
if opt matches { Some(x) && x > 0 } { ... }     // OK: guard inside braces

// Match with guard
let label = match value {
    Some(x) && x > 100 => "large",
    Some(x) && x > 10 => "medium",
    Some(_) => "small",
    null => "none",
};

// Match with block body
let desc = match value {
    Some(n) => {
        let doubled = n * 2;
        `value is ${doubled}`
    },
    null => "no value",
};

// Range patterns
let grade = match score {
    0..<60   => "F",
    60..<70  => "D",
    70..<80  => "C",
    80..<90  => "B",
    90..=100 => "A",
    _ => "invalid",
};
// A float pattern takes -0.0 where it takes 0.0, and f64::NAN every NaN.
// One exact float other than a zero, ±Inf or NaN warns: match a range instead.
let unit = match x { f64::NAN => 0, 0.0..<1.0 => 1, 1.5 => 2, _ => 3 };  // `1.5` warns
// A bound may be a constant (a global, `Type::CONST`): compared when it runs
let band = match n { LOW..<HIGH => 1, _ => 0 };

// Type patterns: `p: T` in any pattern position; a `let` annotation is one.
// Narrowing a resource to one that extends it asks the host, so it is
// refutable, and a match over type patterns ends in `_`.
let value = match node {
    input: HtmlInputElement => input.value(),
    _ => "",
};
let input: HtmlInputElement = el else { return; };

// Constant patterns: `== NAME` matches an immutable global or associated const
// by value, and a qualified path (`i32::MAX`, `tok::TK_FOO`) does without `==`.
// A bare name binds even where a global takes it, and `shadowed_name` warns.
let kind = match token {
    == TK_FOO | == TK_BAR => "keyword",
    i32::MAX              => "max",
    _                     => "other",
};
// let == LIMIT = v else { … };   // warns (binding_free_let_else): write an `if`
```

Semicolons do not have particular semantics; they are just separators to statements. Convention in `wado format`: single-line block does not use semicolon.

```wado
let a = if cond() { 1 } else { 2 };   // either 1 or 2
let b = if cond() { 1; } else { 2; }; // ditto
```

### Labeled Blocks

A named block that `break LABEL` leaves from any depth inside it. Wado's only
non-local jump: it replaces loop labels, labeled `continue`, and `goto`, and it
is the block form that carries a value. See
[the spec](./spec-control-flow.md#labeled-blocks).

The label is required, since an unlabeled `{ ... }` is a struct literal. A
nested block may reuse a label, and `break` takes the innermost.
`break LABEL: ()` says what `break LABEL` says.

```wado
// Leave a whole loop nest with one break; the tail is the path no break took.
search: {
    for let r of 0..<grid.len() {
        for let c of 0..<grid[r].len() {
            if grid[r][c] == needle { hit = [r, c]; break search; }
        }
    }
    hit = [-1, -1];
}

// Guard chain: `break LABEL` skips the rest, so the guards stay flat.
attempt: {
    if !consume(&toks, &mut pos, TK_A) { break attempt; }
    if !consume(&toks, &mut pos, TK_B) { break attempt; }
    matched = pos;
}

// As an expression: `break LABEL: expr` and the trailing statement are both
// branches, must agree on one type, and coerce to the type expected at the
// use site. A tail that is not a value yields `()`.
let first_even = find: {
    for let x of xs {
        if x % 2 == 0 { break find: x; }
    }
    -1
};
```

### Branch Hints

`builtin::cold_path()` marks the path containing it as rarely executed, and
changes nothing the program computes. It hints that the other side of the
branch is the likely one. It is a statement rather than a condition wrapper, so
it also works in a `match` or `if let` arm, where no boolean is available. See
[the spec](./spec-control-flow.md#branch-hints).

```wado
if i >= len {
    builtin::cold_path();
    panic("index out of bounds");
}

// On the fall-through after a diverging guard, it hints the guard as likely.
if let Some(v) = fast_path(key) {
    return v;
}
builtin::cold_path();
return slow_path(key);
```

## Assert

`assert` behaves like power-assert, in a test or in ordinary code. No build
removes one; `-Os` (`-f bare-asserts`) drops only its message. See
[the spec](./spec-assertions.md).

```wado
assert x > 0;
assert x > 0, "x must be positive";
```

A `contract` clause states what a caller owes. An unmarked call checks it in
every build; a call marked `vouched` vouches for it, and only a build that
checks contracts checks it: `wado test` at any level, `-O0` and `-O1` (the
default of `wado run`, `wado serve` and `wado test`), or `-f contract-checks`. A
clause runs at the call, so a `return` or `?` inside it is an error. See
[the spec](./spec-assertions.md#contract-checks).

```wado
fn half(n: i32) -> i32
    contract n % 2 == 0, "n must be even"   // any number; no effects or writes
{
    return n / 2;
}

half(4);             // checked, always
vouched half(4);     // the caller vouches; checked only where the build checks

trait Pick {
    fn pick(&self, i: i32) -> i32
        contract i >= 0;   // binds every impl, which then writes no clause
    fn peek(&self, i: i32) -> i32;   // states none: an impl may state its own
}
```

Mark a call `vouched` where the code around it plainly keeps the contract,
not where the call is hot.

```wado
for let i of 0..<xs.len() {
    sum += vouched xs[i];   // the loop bound keeps i in range
}
```

## Functions, Methods, and Closures

### Functions

```wado
fn add(a: i32, b: i32) -> i32 {
    return a + b;
}

// With effects
fn greet(name: String) with Stdout {
    println(`Hello, ${name}!`);
}

// Module public (accessible from other Wado modules)
pub fn api_function() -> i32 {
    return 42;
}

// Component export (public API at CM boundary)
export fn run() { ... }

// Default args, trailing only
fn connect(host: String, port: i32 = 8080) { ... }
connect("localhost");           // → connect("localhost", 8080)

// Type parameters take defaults too; Rust allows these on types only
fn info<T: Serialize = NoFields>(message: String, fields: T = NoFields {}) { ... }
info("started");                // → info::<NoFields>("started", NoFields {})
```

A function must have `return` if it returns a value. Default expressions must be effect-free; `export fn` and closures cannot have defaults. On a trait method both kinds of default belong to the trait: the `impl` restates the parameters without them, and the call site fills them from the declaration.

### Declared Absence

A name Wado deliberately does not offer is declared, not simply missing, so a
call to it reports why instead of "no method named". See
[the spec](./spec-attributes.md#unavailablereason).

```wado
impl File {
    #[unavailable("write `open_with(Options::default())` instead")]
    pub fn open(&self);                     // a name that never existed

    #[unavailable("removed in 0.5.0; use `open_with`")]
    pub fn open_timeout(&self);             // a name that was taken out
}
```

The reason is required, and it is the attribute's only argument: a removal
writes its own version into the sentence. The declaration reserves a name rather
than a signature, so the parameters it lists are never checked against a call.
Write `self` to reserve the instance name and leave it out to reserve the static
one. It goes on a module function, or on a method of an `impl`, a trait or a
resource, where it may take back a name the resource inherits.

### Local Items

`struct` and `type` (newtype) may be declared inside a function body, scoped to
the declaring block. See [the spec](./spec-expressions.md#local-item-definitions).

```wado
fn area(width: i32, height: i32) -> i32 {
    let s = Size { width, height };            // in scope before its
    struct Size { width: i32, height: i32 }    // declaration, unlike `let`
    return s.width * s.height;
}
```

Always private, and shadows a same-named module-level item.
Either may be generic. A local `enum`/`variant`/`flags` and a local
`impl`/`trait` are specified but do not work yet; see the
[known gaps](./wep-2026-07-09-local-item-definitions.md#known-gaps).

### Methods

```wado
impl Point {
    fn sum(&self) -> i32 {
        return self.x + self.y;
    }

    fn reset(&mut self) {
        self.x = 0;
        self.y = 0;
    }

    // Static method (no self parameter)
    fn origin() -> Point {
        return Point { x: 0, y: 0 };
    }
}

let mut p = Point { x: 1, y: 2 };
let s = p.sum();
p.reset();
let origin = Point::origin();
```

### Closures

See [the spec](./spec-functions.md#closures).

```wado
// Expression body
let add_one = |x: i32| x + 1;

// Block body: a function body, so only `return` gives it a value
let compute = |x: i32| {
    let doubled = x * 2;
    return doubled + x * 3;
};
let unit = || { 1 };                        // fn() -> (): the `1` is a statement

// Struct literal return
let make_point = |x: i32, y: i32| Point { x, y };

// A variable a closure reads is copied when the closure is made
let mut multiplier = 10;
let scale = |x: i32| x * multiplier;        // fn(i32) -> i32
multiplier = 20;
assert scale(2) == 20;                      // warns (stale_reference): 10 was copied

// A variable it writes is lent to it: bind it with `let mut`, call it or lend
// it by `&mut`, but never store it, return it or pass it by value
let mut count = 0;
let mut inc = || count += 1;
inc();
inc();
assert count == 2;
// return inc;                              // Error: it writes `count`

// State that a stored closure changes lives in a `Shared`
let hits = Shared::new(0);
let hit = || hits.value += 1;               // copies the cell, so it may be kept

// What a parameter says of the closure it takes
fn keep(f: fn(i32)) { ... }                 // may store it
fn each(f: &fn(i32)) { ... }                // only calls it
fn repeat(f: &mut fn()) { ... }             // only calls it, and it may write
each(&|x| println(`${x}`));                 // the call writes the marker
repeat(&mut || count += 1);

// A parameter type comes from the expected fn type; annotate only where
// nothing supplies one (the `let`s above).
let f: fn(i32) -> i32 = |x| x + 1;
```

### Generics

```wado
fn identity<T>(x: T) -> T {
    return x;
}

impl Container {
    fn transform<T, U>(&self, a: T, b: U) -> T {
        return a;
    }
}

// Turbofish syntax (explicit type arguments)
let x = identity::<i32>(42);
let y = container.transform::<i32, i64>(10, 20);
let arr = List::<i32>::with_capacity(10);  // turbofish for generic statics

// `Self = T` closes a trait's turbofish and binds the receiver, where no
// argument does: Rust's `<S as Conv<i32>>::make()`
let made = Conv::<i32, Self = S>::make();
let tag = Mk::<Self = S>::tag();

// Variadic type packs: operate on tuples of any arity
fn variadic_identity<..T>(x: [..T]) -> [..T] {
    return x;
}
let t = variadic_identity([1, "hello", true]); // t: [i32, String, bool]

// Mixed scalar + pack parameters
fn prepend<A, ..T>(a: A, rest: [..T]) -> [A, ..T] {
    return [a, ..rest];  // value spread: splice rest into tuple
}

// More than one pack: each is settled by the argument carrying it alone, so a
// turbofish spells each as its own tuple. `[..A, ..B]` settles neither: a
// sibling parameter, a turbofish or an annotation does, or else each is empty.
fn concat<..A, ..B>(a: [..A], b: [..B]) -> [..A, ..B] {
    return [..a, ..b];
}
concat([1, "x"], [true]);                 // A = [i32, String], B = [bool]
concat::<[i32], [bool, String]>([1], [true, "x"]);

// A pack on either side of a scalar: no argument places `K`, so spell them all.
fn middle<..Pre, K, ..Post>(t: [..Pre, K, ..Post]) -> i32 { ... }
middle::<[i32], String, [bool]>([1, "mid", true]);   // 3
// middle([1, "mid", true]);              // ERROR: cannot infer `K`

// A spread over a non-pack type: a tuple of any length, every element that type
fn sum(values: [..i32]) -> i32 { ... }
sum([1, 2, 3]);                           // 6
fn collect<T>(items: [..T]) -> List<T> { ... }   // a walk binds `T` itself

// Value spread (works with any tuple, not just packs)
let a = [1, "hello"];
let b = [..a, true];   // [i32, String, bool]

// Type pack expansion: call a static method on each type in the pack
fn make_defaults<..T: Default>() -> [..T] {
    return [..T::default()];   // expands to [T_0::default(), T_1::default(), ...]
}

// Tuple comprehension: one result element per source element; the braces hold
// one expression. `.enumerate()` binds the index, which doubles as a subscript.
impl<..T: Doubled> Doubled for [..T] {
    fn doubled(&self) -> [..T] {
        return [for let v of self { v.doubled() }];
    }
}

// A pack is walked, never indexed by a literal: its arity and per-position
// types are only known once it expands. Only a scalar ahead of the pack has a
// fixed position.
fn head<A, ..T>(t: &[A, ..T]) -> A {
    return t.0;          // OK: ahead of the pack
    // return t.1;       // Error: lands on the pack
}

// That limit is on reading a value. In type position a pack takes a scalar on
// either side, and the match splits the tuple type across them. `Tag` here is
// any type carrying the list as a parameter.
fn drop_last<..Rest, Last>(t: &Tag<[..Rest, Last]>) -> Tag<[..Rest]> { ... }
fn drop_ends<First, ..Mid, Last>(t: &Tag<[First, ..Mid, Last]>) -> Tag<[..Mid]> { ... }

// This shortens a type, never a value. Over a bare tuple the same signature is
// declarable but not implementable: returning the argument is a type error, a
// comprehension keeps the arity it walked, and nothing else builds the shorter
// tuple.
// fn drop_last<..Rest, Last>(t: [..Rest, Last]) -> [..Rest]

// A pack bound through another parameter's associated type is projected from
// it, so the call site names neither.
fn arity<T: Parts<Items = [..P]>, ..P>(t: &T) -> i32 { ... }
arity(&tri);             // ..P comes from `Tri::Items`
```

## Visibility

Visibility has two orthogonal axes: a scope ladder (`internal` / `pub`) and a
CM-surface flag (`export`). `core:*` and `wasi:*` are each their own package.

| Keyword    | Axis    | Reach                                     |
| ---------- | ------- | ----------------------------------------- |
| (none)     | scope   | The defining file (private)               |
| `internal` | scope   | Other files in the same package           |
| `pub`      | scope   | Other Wado packages — the library API     |
| `export`   | CM flag | Also lowered at the CM boundary (`⟹ pub`) |

```wado
fn helper() { }               // file-private (default)
internal("./lower.wado", "./g4/**") fn rule() { }  // this file and the modules named
internal fn build_ast() { }   // package-internal
pub fn map() { }              // library API (Wado-native)
export fn run() { }           // library API + CM boundary
```

A path in `internal(…)` starts with `./` or `../` and is a path pattern. A
module's `#![internal("./p", …)]` bounds every item in it, so the module holds
no `pub` item. See [the spec](./spec-modules.md#path-scoped-reach).

`internal` and `pub` are mutually exclusive; `export` already implies `pub`, so
`pub export` is just `export`. Importing a symbol that is not visible at the
import site (file-private, or `internal` from another package) is a compile
error. Struct fields take the same modifiers.

`export` goes on a `fn`, a `use` or a type declaration only: a `global`, a
`trait` or an `impl` has no Component Model counterpart, so `export` on one is
an error. See [the spec](./spec-modules.md#visibility).

A `use` with a visibility modifier re-exports at that reach. It may narrow what
it names but never widen it, so `pub use { x }` requires a `pub` `x`. The facade
pattern is the narrowing one: the entry module publishes the API under its own
names, and consumers never name the files behind it.

```wado
pub fn compute() { }                        // the implementation file's API
pub use { compute } from "./impl.wado";     // published under this module's name
internal use { helper } from "./impl.wado"; // a `pub` helper, kept in the package
```

## Traits

```wado
trait Greet {
    fn greet(&self) -> String;
}

impl Greet for Person {
    fn greet(&self) -> String {
        return `Hello, ${self.name}!`;
    }
}

// Default methods
trait Summary {
    fn title(&self) -> String;

    fn summary(&self) -> String {
        return `Title: ${self.title()}`;
    }
}

// Associated type
trait Container {
    type Item;

    fn get(&self) -> Self::Item;
}

impl Container for IntBox {
    type Item = i32;
    fn get(&self) -> Self::Item { return self.value; }
}

// Generic associated type: a family, one type per argument list
trait Store {
    type Buf<E: Elem>: Len;          // bounds on the parameter and on the type
    fn hold<E: Elem>(&self, items: List<E>) -> Self::Buf<E>;
}
impl Store for Weigher {
    type Buf<E: Elem> = Weighed<E>;  // the trait's parameters, names the impl's own
    ...
}
fn measure<S: Store, E: Elem>(s: &S, items: List<E>) -> i32 {
    return s.hold(items).len();      // S::Buf<E>: Len
}
```

Traits use static dispatch. Use `Self::TypeName` to refer to associated types.

### Prelude Traits

```wado
// For arithmetic operators; `a + b` is `T::Output`, so a generic body
// folding back into its own parameter writes `T: Add<Output = T>`
trait Add<Rhs = Self> with () { type Output; fn add(&self, rhs: &Rhs) -> Self::Output; }

// For == and != operators. A relation compares one type, so Eq, like Ord,
// takes no `Rhs`; an operation such as Add keeps one.
affine trait Eq with () { fn eq(&self, other: &Self) -> bool; }

// A total order: what `<` `<=` `>` `>=`, `sort()`, `TreeMap` and a `T: Ord`
// bound read, on every type. `a == b` exactly when `cmp` answers `Equal`.
// A float is IEEE except that every NaN is one value, equal to itself and
// greatest, and -0.0 == 0.0: -Inf < … < +Inf < NaN. Test a NaN with is_nan().
affine trait Ord: Eq with () { fn cmp(&self, other: &Self) -> Ordering; }

// For default value (implemented for primitives, String, List<T>,
// Option<T>, HashMap<K, V>; not Result)
affine trait Default with () { fn default() -> Self; }

// For [] operators. List's and Slice's impls require the index in range, so
// `vouched xs[i]` on one skips the range check as a marked call does.
affine trait Index<I> with () { affine type Output; fn index(&self, index: I) -> &Self::Output; }
affine trait IndexMut<I>: Index<I> with () { fn index_mut(&mut self, index: I) -> &mut Self::Output; }
affine trait IndexAssign<I>: Index<I> with () { fn index_assign(&mut self, index: I, value: Self::Output); }  // `c[i] = v`
// `[c[i], c[j]] = [c[j], c[i]]` calls it: the elements move, affine ones too
affine trait IndexSwap<I> with () { fn index_swap(&mut self, a: I, b: I); }

// For string template interpolation
pub affine trait Display with () { fn fmt(&self, f: &mut Formatter); } // stringify with specifiers

// What every error type is. It adds nothing to Display, so `E: Error` says
// only that the failure has a readable reason.
pub affine trait Error: Display with () { }

// For parsing a value from a string. The parameter takes a `StrSlice` among
// the rest, so parsing a field out of a larger buffer allocates no substring.
// `Err: Error`, so a caller reaching it through the bound can always report
// the reason.
pub trait FromStr with () {
    type Err: Error;
    fn from_str<S: AsStrSlice>(s: S) -> Result<Self, Self::Err>;
}

// Forgiving sibling of FromStr for human-supplied strings: accepts casing,
// radix prefixes (0x/0o/0b), `_` digit separators, and alternate bool words
// (1/0). Never trims whitespace. See WEP: Lenient String Parsing.
pub trait LenientFromStr with () {
    type Err: Error;  // built-in impls all use LenientParseError
    fn from_str_lenient<S: AsStrSlice>(s: S) -> Result<Self, Self::Err>;
}

// Value-to-value conversion. `Err: Error` for the same reason FromStr's is.
// The stdlib impls all use `ConvertError`.
pub affine trait From<affine T> with () { fn from(value: T) -> Self; }
pub affine trait TryFrom<affine T> with () {
    type Err: Error;
    fn try_from(value: T) -> Result<Self, Self::Err>;
}
```

### Trait Bounds

See [the spec](./spec-traits.md#trait-bounds).

```wado
struct SortedPair<T: Ord> { first: T, second: T }
struct PrintableOrd<T: Ord + Printable> { value: T }

fn max<T: Ord>(a: T, b: T) -> T {
    if a > b { return a; }
    return b;
}

// `=` pins an associated type and `:` bounds one, in any bound
fn total<I: Iterator<Item = i32>>(it: I) -> i32 with _ { ... }
fn join<I: Iterator<Item: Display>>(it: I) -> String with _ { ... }

// An impl declares its type parameters in `impl<...>`, as Rust does. A name
// the list does not hold is a type the module declares.
impl<T> List<T> { ... }
impl<K: Ord, V> TreeMap<K, V> { ... }
impl Display for List<i32> { ... }   // one instantiation declares none

// Bounded impl blocks — methods only available when bound is satisfied
impl<T: Ord> List<T> {
    pub fn sort(&mut self) { ... }
}

// Bounded trait impl — Pair<T> implements Eq only when T: Eq
impl<T: Eq> Eq for Pair<T> {
    fn eq(&self, other: &Self) -> bool {
        return self.first == other.first && self.second == other.second;
    }
}
```

### Auto-Derived Traits

`Eq`, `Ord`, `Default`, `Hash`, `Serialize`, and `Deserialize` are _bound-driven_: they are derived where a use or bound needs them, no marker required. A plain struct is comparable, hashable and serializable with no declaration:

```wado
struct Point { x: i32, y: i32 }
Point { x: 1, y: 2 } == Point { x: 1, y: 2 };  // Eq derived here
to_string(&Point { x: 1, y: 2 });              // Serialize derived here
```

An empty marker `impl Trait for T;` asserts conformance: the compiler checks `T` is eligible and errors if not. Optional for these traits, but it documents intent.

```wado
struct Broken { retries: i32 = 3, name: String }
impl Default for Broken;   // ERROR: `name` has no default expression
```

`From` takes the same marker. Nothing derives it from a use, so the marker is
what asks for one. On a variant, `impl From<T> for V;` wraps the value into the
single case whose payload is `T`.

```wado
variant ServiceError { Network(NetworkError), Timeout(TimeoutError) }
impl From<NetworkError> for ServiceError;   // -> ServiceError::Network(e)
```

`${x:?}` / `${x:#?}` (`Inspect`, plainly or indented) work for every type. `${x}` (`Display`) uses the type's `impl Display`: primitives, `String`, plain enums (bare case name, e.g. `Red`), and newtypes (inherited from the base) have one; other types need a hand-written impl, else `${x}` is a compile error and `${x:?}` gives the debug form. `${x:#}` runs the same `Display` with `Formatter.alternate` set.

A hand-written `impl Trait for T { … }` always wins. See [the spec](./spec-traits.md#derivation-policy).

Every standard library error type implements `Display` and `Error`, so
`` `${e}` `` renders the reason. A wider error that carries a narrower one
interpolates it rather than wording the failure again. It declares
`impl From<Narrower> for Wider`, so `?` converts at the call site:

```wado
impl From<Utf8Error> for ParseError;

fn percent_decode(input: String) -> Result<String, ParseError> {
    let bytes = decode_octets(input)?;
    return Result::Ok(String::try_from_utf8(bytes)?);   // Utf8Error -> ParseError
}
```

## Associated Constants

```wado
impl f64 {
    pub const PI: f64 = 3.14159265358979323846;
}

let pi = f64::PI;
let max = i32::MAX;
```

Primitives provide built-in constants: `f64::PI`, `f64::INFINITY`, `f64::NAN`, `f64::MAX`, `f64::EPSILON`, `i32::MAX`, `i32::MIN`, etc. Every float type, `f16` and `bf16` included, carries Rust's limits (`MAX`, `MIN`, `MIN_POSITIVE`, `EPSILON`, `MANTISSA_DIGITS`, …). See [`core:prelude`](./stdlib-core-prelude.md).

## Primitive Type Methods

See [`core:prelude`](./stdlib-core-prelude.md) for the full API.

```wado
f64::sin(x)    f64::cos(x)    f64::sqrt(x)
f64::abs(x)    f64::ceil(x)   f64::floor(x)
f64::pow(x, y) f64::ln(x)     f64::exp(x)
f64::mul_add(x, y, z)
f64::min(x, y)     f64::max(x, y)       // by the order: max(1.0, NaN) is NaN, min is 1.0
f64::ieee754_min(x, y) f64::ieee754_max(x, y)  // IEEE's: NaN when either is, one instruction
f64::clamp(x, lo, hi)                   // a NaN x stays NaN; a NaN bound traps

x.is_nan()     x.is_finite()    // where x is f64 or f32
x.ieee754_lt(y)  x.ieee754_eq(y)        // IEEE's: false on a NaN (`_ne` true), one instruction

f64::from_str("3.14")                 // Result<f64, ParseFloatError>
i32::from_str("42")                   // Result<i32, ParseIntError>
i32::from_str_hex("ff")               // Result<i32, ParseIntError> (radix 16)
i32::from_str_radix("1010", 2)        // Result<i32, ParseIntError> (radix 2..=36)
i32::from_str("xyz42abc".as_str_slice().slice(3, 5))  // no substring alloc

i32::min(a, b)  i32::max(a, b)
i32::clamp(v, lo, hi)                 // traps when lo > hi
i32::abs(x)                           // i32::MIN wraps to itself
x.div_floor(2)                        // x = -7: -4, toward -Inf (signed types only)
x.div_ceil(2)                         // x = -7: -3, toward +Inf (every integer type)

// char classification and conversion
let code = 'A' as i32;                // 65
let c = char::from_u32(65);           // 'A'; traps on a surrogate or past 0x10FFFF
let d = char::try_from(n);            // Result<char, ConvertError>, for a u32
let e = vouched char::from_u32(65);   // if you have already validated the value
'A'.is_ascii_uppercase()              // true
'a'.is_ascii_lowercase()              // true
'A'.to_ascii_lowercase()              // 'a'
'a'.to_ascii_uppercase()              // 'A'

'a'.is_hexdigit()                     // true
'a'.hex_digit_value()                 // 10 (panic if the char is not a hex digit)
```

## Iterators

See [the spec](./spec-standard-traits.md#iterator-traits).

`Iterator` provides `next()`. `IntoIterator` starts a walk over a collection. A `for-of` walks an iterator in place, so a binding it walks is `let mut`.

```wado
// List iteration
let arr: List<i32> = [1, 2, 3, 4, 5];
for let x of arr { println(`${x}`); }

// Explicit iterator
let mut iter = arr.into_iter();
iter.next();                              // Option<i32>
let two = iter.take(2).collect();         // an adapter takes a copy: iter has not advanced
for let x of iter { break; }              // a loop advances iter where it is
let rest = iter.collect();                // List<i32> (default target)
let bytes: ByteList = s.bytes().collect(); // any FromIterator target, incl. a newtype over List

// Combinators: the closure's parameter types come from the call
let doubled = arr.into_iter().map(|x| x * 2).collect();            // [2, 4, 6, 8, 10]
let evens = arr.into_iter().filter(|x| x % 2 == 0).collect();      // [2, 4]
let acc = arr.into_iter().fold(0, &|acc, x| acc + x);              // 15

// sum/product/min/max and the _by/_by_key variants work on any iterator
let sum = arr.into_iter().sum();                                   // Some(15)
let hi = arr.into_iter().map(|x| x * 2).max();                     // Some(10)

// Chaining
let result = arr.into_iter()
    .filter(|x| x > 2)
    .map(|x| x * 10)
    .collect();  // [30, 40, 50]
```

### Custom Iterables

Implement `IntoIterator` to make custom types work with `for-of`. See [`core:prelude`](./stdlib-core-prelude.md) for trait definitions.

## Ranges

See [the spec](./spec-expressions.md#ranges).

Two range types: `RangeExclusive<T>` and `RangeInclusive<T>`. Both are generic structs in `core:prelude`.

```wado
// Range expressions
0..<10             // RangeExclusive<i32>: [0, 10)
1..=10             // RangeInclusive<i32>: [1, 10]
'a'..='z'          // RangeInclusive<char>

// Iteration (integers and char via Step trait). A range is a value, not an
// iterator: a loop leaves it as it is, and an adapter starts from into_iter().
for let i of 0..<5 { println(`${i}`); }    // 0, 1, 2, 3, 4
for let c of 'a'..='e' { print(`${c}`); }  // abcde
for let i of (0..<10).into_iter().step_by(3) { ... }   // 0, 3, 6, 9
```

## Effects

See [the spec](./spec-effects.md#effect-declaration-in-functions).

```wado
fn write_file(path: String, data: String) with FileSystem { ... }
fn main() with (Stdout, FileSystem) { ... }        // more than one → parentheses
fn add(a: i32, b: i32) -> i32 { return a + b; }  // no `with` = no effects

// Same rule in every position, so a comma after a bare effect is the list's.
fn apply<T, effect E>(f: fn(T) -> T with E, x: T) -> T { ... }   // two parameters
fn both(f: fn() with (Stdout, Stderr), x: i32) { ... }           // two parameters

// A trait method's `with` clause bounds every impl of it. A call requires what
// the trait declares, since through a bound there is no impl to read.
trait Source with _ { fn next(&mut self) -> i32 with Stdout; }
impl Source for Loud {
    fn next(&mut self) -> i32 with Stdout { ... }   // matching; more is an error
}
fn draw<S: Source>(s: &mut S) -> i32 with Stdout { return s.next(); }

// A `with` clause on the trait itself bounds the methods that declare none:
// `with ()` forbids every effect, `with Stdout` hands that one to each impl,
// and `with _` lets each impl bring its own.
trait Tick with _ { fn tick(&mut self) -> i32; }
impl Tick for Loud { fn tick(&mut self) -> i32 with Stdout { ... } }
impl Tick for Quiet { fn tick(&mut self) -> i32 { ... } }
fn run<T: Tick>(t: &mut T) -> i32 with _ { return t.tick(); }
// `run(&mut loud)` requires Stdout at the call; `run(&mut quiet)` requires none

// A head that writes nothing reads as `with _`, and is diagnosed (a `pub`
// trait warns, a private one reports an info). Waive it while deciding:
#[allow(undecided_effects)]
trait Undecided { fn tick(&mut self) -> i32; }

// A method may say `with ()` under any head but `with ()`: pure in every impl.
trait Source with _ {
    fn next(&mut self) -> i32;
    fn label(&self) -> String with () { return "source"; }
}

// Iterator and IntoIterator are open: a `next` may perform I/O, and a loop
// over it demands what it performs.

// Effect in function type position
fn for_each(items: List<i32>, f: fn(i32) with Stdout) with Stdout {
    for let item of items { f(item); }
}

// Generic effects — polymorphic over effects
fn wrapper<effect E>(f: fn() with E) with E {
    f();
}

fn apply<T, effect E>(f: fn(T) -> T with E, x: T) -> T with E {
    return f(x);
}

// `with _` is sugar for it: every `_` in one signature is the same parameter,
// so `wrapper` above is `fn wrapper(f: fn() with _) with _`.

// Taken as a value, an expected fn type settles E; a turbofish cannot
let pure: fn(fn()) = wrapper;                        // E = (none)

// E is inferred from the closure's effects at each call site
wrapper(|| { println("hello"); });     // E = Stdout
let x = apply(|n| n + 1, 41);          // E = (none)
let y = apply(|n| {                    // E = Stdout
    println(`${n}`);
    return n * 2;
}, 21);

// E resolves to the union of effects from all function-typed arguments
fn run_both<effect E>(f: fn() with E, g: fn() with E) with E {
    f();
    g();
}
run_both(
    || { println("stdout"); },    // Stdout
    || { eprintln("stderr"); },   // Stderr
);  // E = Stdout + Stderr
```

### Effect Handlers

See [the spec](./spec-effects.md#handlers).

An effect handler is an `impl Effect for Type` where the methods end in `resume value;` to continue the suspended computation. The `with` block installs handlers for the duration of its `do` body. The `=>` arrow reads as "calls to E dispatch to h".

```wado
interface Counter {
    fn next() -> i32;
}

struct MyCounter { value: i32 }

impl Counter for MyCounter {
    fn next(&mut self) -> i32 {
        self.value += 1;
        resume self.value
    }
}

fn main() {
    let mut m = MyCounter { value: 0 };
    with Counter => &mut m do {
        let a = Counter::next();   // 1
        let b = Counter::next();   // 2
    }
    // Multiple handlers — comma-separated
    // with Stdin => &mut s, Stdout => &mut o do { ... }
}
```

`resume value;` (only valid inside a handler) hands `value` back to the caller of the operation. Like `return`, it is a statement with no value of its own. Every path through a handler method ends in one (`resume ()` included) or diverges; `return` and `?` are errors there, outside a closure.

An `interface` is a trait with a different dispatch story, so its members are written as a trait's are. An operation with a body declares its default implementation: what it does when dispatched with no handler installed, and what fills a handler that leaves the operation out. Without one, an unhandled operation traps. A parameter may take a default, filled in at the call site. Beyond a name, parameters and a return type an operation declares nothing else (no receiver, effects or type parameters); see [the spec](./spec-effects.md#default-implementations).

```wado
interface Log {
    fn emit(message: String) {
        debug_eprintln(message);   // no handler installed: degrade, don't trap
    }

    fn level() -> i32;             // no default: unhandled dispatch traps
}
```

## Entrypoints

The entrypoint is defined in a world, which requires `export` keyword.

`run()` is the entry point for `wasi:cli/command`:

```wado
use { println, Stdout } from "core:cli";

export fn run() with Stdout {
    println("Hello!");
}
```

Any name provides a world export through `export(World::name)`, in place of the
function of that name:

```wado
use { println, Stdout } from "core:cli";
use { Command } from "wasi:cli";

export(Command::run) fn main() with Stdout {
    println("Hello!");
}
```

In a package, a module that `wado.toml` does not map to a world, such as a tool
or a script, names its world this way. See [the spec](./spec-worlds.md#a-members-world).

`handle(request)` is the entry point for `wasi:http/service`. It must be `async` because HTTP handlers use the Component Model async calling convention:

```wado
use { Request, Response, ErrorCode, Headers, Trailers } from "wasi:http";

export async fn handle(request: Request) -> Result<Response, ErrorCode> with Response {
    let [trailers_rx, trailers_tx] = Future::<Result<Option<Trailers>, ErrorCode>>::new();
    let headers = Headers::new();
    let [response, _tx_future] = Response::new(move headers, null, move trailers_rx);

    // task return: delivers result without ending the function
    task return Result::<Response, ErrorCode>::Ok(move response);

    (move trailers_tx).write(Result::<Option<Trailers>, ErrorCode>::Ok(null));
}
```

`task return expr;` delivers the function's result to the CM runtime without terminating the function. Valid only inside `export async fn`, and required there: a body carrying none can never deliver, so the compiler rejects it. One under a branch is fine; a path that misses it traps, and so does a second one. `return expr` and `?` are forbidden in its body; a bare `return` ends it. A Wado call of such a function gets the delivered value back as an ordinary return value, so a test can assert on it.

## Test Blocks

Test blocks compile to the `test` world. Files with test blocks are discovered and executed by `wado test`:

```sh
wado test                            # walk the current directory for every *.wado file
wado test file.wado                  # run a specific file
wado test --filter '**/*pattern*'    # keep files whose path matches the pattern
wado test --test-name 'addition'     # run only test blocks whose name contains "addition"
wado test file.wado --test-name add  # narrow both: this file, those test names
wado test --since origin/main        # only what the branch's change reaches, in a workspace
wado compile --world test file.wado  # compile a single file with the test world
wado test --coverage                 # also report the lines, branches and functions run
wado test --pgo                      # run the #[workload] tests into pgo/default.pgo
```

`#[coverage(off)]` on a `fn` or an `impl` (`#![coverage(off)]` on a module)
leaves code no test can reach out of the report.

Discovery walks the current directory for every `*.wado` file, skipping what
git ignores, submodules, dot-prefixed entries, and nested `wado.toml`
boundaries (each sub-package is run in its own context). Add
`[test].exclude = ["..."]` to `wado.toml` to skip extra paths. A file without
`test` blocks still compiles, on its own or with a file that imports it.

`--filter <pattern>` is a [path pattern](./spec-path-patterns.md),
not a regex: `*` stays inside one path component and `**` spans any number. To
match a file name at any depth, write `'**/*foo*'`. It matches a file's path
from the working directory. The runner exits non-zero
on any compile failure, test failure, or `#[TODO]` test that unexpectedly
passed.

A run also reads each package's `*.md` files. A `wado` block preceded by
`<!-- {"source": "./tests/readme_test.wado"} -->` must appear verbatim in that
file, and the run must compile it; every `wado` block of a package's
`README.md` names one. See [the spec](./spec-testing.md#markdown-examples).

`--test-name <pattern>` selects individual `test "name"` blocks the way
`cargo test <name>` does: a case-sensitive substring match against the test's
original name (matched against the source name, so multibyte names work).
It is repeatable, and a test runs if its name contains any of the patterns.

```wado
test {
    assert fib(10) == 55;
}

test "addition works" {
    assert 1 + 1 == 2;
}

// Expect-trap test: passes when the body traps
#[expect_trap]
test "panics on invalid input" {
    panic("bad input");
}

// TODO test: reported on a separate axis from pass/fail.
// Pending (traps) = expected. Unexpectedly passed = must remove #[TODO].
#[TODO]
test "not yet implemented" {
    panic("TODO: implement this");
}

// Timeout override. The default is 5 seconds, and a test that runs longer is
// interrupted and fails.
#[timeout(seconds = 30)]
test "large data processing" {
    process_large_dataset();
}

// Workload: runs like any test, and `wado test --pgo` records what it ran into
// the package's profile, `pgo/default.pgo`. It must not trap.
#[workload]
test "typical request" {
    assert route("/users/42").is_some();
}

// Synopsis test: runs like any test; `wado doc` renders its body as the
// module's `## Synopsis` section.
#[synopsis]
test {
    struct Point { x: i32, y: i32 }

    let p = Point { x: 3, y: 4 };
    assert p.length() == 5.0;
}
```

## Compile-Time Literals

```wado
let file = #file;           // current source file path (String)
let line = #line;           // current line number (i32)
let func = #function;       // current function name (String)
let data = #data;           // __DATA__ section content (String)

let src = #include_str("./runtime.wado");  // include file as String
let icon = #include_bytes("./icon.png");   // include file as ByteList
```

`List::from_le_bytes` reads a byte literal as little-endian numbers. See
[the spec](./spec-literals.md#embedded-data).

```wado
let w = List::<f32>::from_le_bytes(#include_bytes("./w.bin"));  // little-endian f32s
let mut out: ByteList = [];
out.push_le(n);                  // n's bytes, least significant first
out.push_be(1.5 as f32);         // most significant first: 3f c0 00 00
```

Paths in `#include_str` and `#include_bytes` are resolved relative to the source file, or name a file a dependency exports (`"lib:pkg/assets/a.txt"`). See [the spec](./spec-literals.md#include_str-and-include_bytes).

## Compile-Time Parameters

`#[param]` on a `global` makes it a build input fed by the `wado` invocation: the type annotation gives the type, the initializer is the fallback, and read sites are ordinary global references.

See [the spec](./spec-attributes.md#param--paramfrom_env----paramname--).

```wado
#[param]
global API_URL: String = "http://localhost";   // -D API_URL=...

#[param(from_env = "PORT")]
global PORT: i32 = 8080;                       // read from an env var

#[param(name = "build.id")]
global BUILD_ID: String = "dev";               // -D build.id=...
```

```sh
wado compile -D API_URL=https://prod.example.com -D PORT=80 app.wado
```

## Standard Library

`core:*` and `wasi:*` modules. Full API in each linked module doc.

### core:prelude

Auto-imported (disable with `#![no_prelude]`). Home of `String`, `List<T>`,
`Option<T>`, `Result<T, E>`, `RangeExclusive`/`RangeInclusive`, the primitive
type methods, and the prelude traits. See [`core:prelude`](./stdlib-core-prelude.md).

```wado
panic("error message");   // log to stderr and trap
unreachable();            // trap on unreachable code

// Comparing a secret (a MAC, a token, an API key): `==` stops at the first
// differing byte, and how long it took says how much of a guess was right.
eq_constant_time(&mac, &expected);   // any AsByteSlice: ByteList, String, …
```

### core:cli

`println` / `eprintln` / `print` / `eprint`, `read_stdin`, `args`,
`program_name`, `env`, `cwd`, `exit`; `debug_println` / `debug_eprintln` print
from any function for debugging, with no effect and past every handler. See
[`core:cli`](./stdlib-core-cli.md).

```wado
use { println, eprintln, print, eprint, read_stdin, Stdin, Stdout, Stderr } from "core:cli";
use { args, program_name, env } from "core:cli";

println("hello");
let input = read_stdin()?;   // Result<ByteList, ErrorCode>, read to its end
for let arg of args() { println(`arg: ${arg}`); }   // what follows the program name
program_name();   // Some("app.wado") under `wado run app.wado`, never the runner
if let Some(home) = env("HOME") { println(`HOME=${home}`); }
```

### core:fs

Whole-file I/O against the first preopened directory (`wado run` grants the
current one), and the `Path` that names a file there. A path means what its
spelling says: only `/` separates, `name/..` cancels by text, and `""` and
`"."` name the preopen. A rooted spelling (`/a`, `C:/a`) or one climbing past
the preopen is refused. Every call that reaches the filesystem resolves its
path when it runs, so ask-then-act (`exists` and then `read`) races; act and
read the error. See [`core:fs`](./stdlib-core-fs.md).

```wado
use fs from "core:fs";
use { Preopens } from "core:fs";                 // the effect, re-exported: no wasi import

let text = fs::read_to_string("docs/spec-overview.md")?;  // Result<String, FsError>
let bytes = fs::read("icon.png")?;               // Result<ByteList, FsError>
let weights = fs::read_linear("w.bin")?.cast::<f32>();  // LinearArray, outside the GC heap
fs::write("build/out.json", &text)?;             // any AsByteSlice; replaces via rename
                                                 // (a non-regular file is refused)
fs::write_in_place("big.bin", &bytes)?;          // truncates instead of replacing
fs::rename("build/a.txt", "build/b.txt")?;       // replaces what b.txt named
fs::create_dir_all("build/reports")?;            // mkdir -p
fs::create_dir("build/reports/today")?;          // one level; parent must exist
fs::remove_file("build/stale.txt")?;
fs::remove_dir("build/empty")?;                  // the directory must be empty
fs::remove_dir_all("build/site")?;               // rm -rf; a missing path is Ok
                                                 // (a path resolving to the preopen is refused)

if fs::exists("wado.toml") { ... }               // no error to discard
fs::try_exists("wado.toml")?;                    // absence only; anything else is the error
let meta = fs::metadata("icon.png")?;            // Metadata { type, size, modified }

for let entry of fs::read_dir("src")? {          // DirEntry { name, type }
    if entry.type matches { _::Directory } { continue; }
}
for let found of fs::walk_dir("src")? {          // lists each directory as it reaches it
    println(`${found?.path}`);                   // Result<WalkEntry, FsError>, deep
}
// `e.path` is a Path from the preopen, so a name is compared as one
for let found of fs::walk_dir(".", |e| e.path.file_name().unwrap() != ".git")? { ... }

// A path pattern, as `wado.toml` and `--filter` read one; `glob` enters only
// the directories a match may lie under
let tests = fs::PathPattern::parse("src/**/*_test.wado")?;   // `?`, `[` reserved; `\*` is a `*`
tests.matches(&fs::Path::parse("src/a/b_test.wado")?);       // true, no I/O
for let found of fs::glob(&tests)? { println(`${found?.path}`); }
for let found of fs::glob("docs/*.md")? { ... }          // text: InvalidPattern if malformed

// A Path folds its text, with no I/O; every call above takes one, or text
let path = fs::Path::parse("a/./b/../c.txt")?;   // "./a/c.txt"; NotPermitted past the preopen
path.join("d")?;                                 // "./a/c.txt/d"; a rooted `d` is refused
path.parent();                                   // Some("./a"); None on the preopen
path.file_name();                                // Some("c.txt"); None on the preopen
path.file_stem();                                // Some("c")
path.extension();                                // Some("txt")

if let Err(e) = fs::read_to_string("missing.txt") {
    eprintln(`error: ${e}`);            // "missing.txt: no such file or directory"
}

let dir = fs::root()?;          // the Descriptor, for anything wasi:filesystem does
```

Streaming a file (rather than holding it) stays on `wasi:filesystem`; see
`example/cat.wado`.

### core:process

Runs a host program, confined to the guest's own grants plus a fixed system
baseline. `availability()` says whether this host can enforce that. The `cmd`
template splits literal text on spaces and keeps each hole one argument, so
no shell ever parses it. See [`core:process`](./stdlib-core-process.md).

```wado
use { cmd, Command, Process } from "core:process";

let head = cmd`git rev-parse HEAD`.read()?;          // ByteList; Err on a nonzero exit
let out = cmd`git commit -m ${msg} -- ${files}`.output()?;  // status, stdout, stderr
let status = Command::new("make").arg("test").inherit_stdio().status()?;
// Less than the guest holds: these paths in place of its directories
let built = cmd`cargo test`.grant_write("checkout").grant_read("vendor").status()?;

let mut child = Command::new("cat").stdin_piped().stdout_piped().spawn()?;
child.stdin.take().unwrap().write_all(b"ping");      // drop it to close the pipe

let server = cmd`./serve`.spawn()?;
server.stop(5_000_000_000)?;   // terminate, then kill after 5 s (a wasi:clocks Duration)
```

### core:collections

`HashMap<K, V>` and `HashSet<T>`, iterating in insertion order. See
[`core:collections`](./stdlib-core-collections.md). `TreeMap` and `TreeSet`
offer the same API for a key that is `Ord` but not `Hash`.

`HashIndex` is the hash table without the keys, for an interner that keeps them
in rows of its own. The caller hashes a key and says which row equals it:
`index.find_or_insert(hash, &|row| keys[row] == key, next_row)`. It is the fast
one and the unguarded one: the hash is used unseeded and as it comes.

`HashMap<K, V>` is also the Wado spelling of the Component Model `map<K, V>`, so
it crosses a component boundary. There `K` must be `bool`, `char`, `String`, or
an integer. A repeated key on the wire takes the last pair's value.

```wado
use { HashMap, HashSet } from "core:collections";

let mut map = HashMap::<String, i32>::new();   // or with_capacity(n)
map.reserve(100);             // room for 100 more entries
map["key"] = 42;              // index assignment
let v = map["key"];           // index access (panics if absent)
let opt = map.get("key");     // fallible access -> Option<V>
map.get_str(view);            // String-keyed map: look up by a view, no key copy
map.contains_key_str(view);   // likewise -> bool
map.remove("key");            // -> bool
map.try_insert("k", 1);       // insert if absent -> bool
map.get_or_insert("k", 1);    // the stored value, or the inserted one
map.update("k", 0, &|n| n += 1); // write in place, `0` inserted first if absent
for let [k, v] of map.entries() { println(`${k}=${v}`); }

let sizes = { small: 1, large: 3 } as HashMap<String, i32>;
let set = ["foo", "bar", "baz"] as HashSet<String>;
set.contains("foo");          // -> bool; set.insert(x) -> bool
set.contains_str(view);       // String set: test a view, no copy
```

### core:serde

Format-agnostic `Serialize` / `Deserialize` framework.
A plain struct derives with no marker, and `#[wire(...)]` applies with or
without one. Wire keys default to the field name; override
with `#[wire(name_policy = "...")]` (per type) or `#[wire(name = "...")]`
(per field). See [`core:serde`](./stdlib-core-serde.md),
[Serialization](./spec-serialization.md#bound-driven-serialize--deserialize) and
[`#[wire(...)]`](./spec-attributes.md#wire).

```wado
struct Point { x: i32, y: i32 }         // serializable, no marker needed

// name_policy: camelCase / snake_case / PascalCase / SCREAMING_SNAKE_CASE /
//             kebab-case / SCREAMING-KEBAB-CASE
#[wire(name_policy = "camelCase")]
struct Event {
    created_at: String,                 // wire key: "createdAt"
    #[wire(name = "type")]
    event_type: String,                 // wire key: "type"
}

struct Config {
    host: String,                       // required — error if missing
    port: i32 = 8080,                   // missing -> 8080
}
impl Deserialize for Config;
```

### core:json

JSON serialization and deserialization. See [`core:json`](./stdlib-core-json.md).

```wado
use { to_string, to_bytes, from_string, from_bytes, to_bytes_pretty, to_bytes_canonical  } from "core:json";

let bytes = to_bytes(&p);                          // UTF-8 bytes
let pretty = to_bytes_pretty(&p);                  // indented
let canon = to_bytes_canonical(&p);                // RFC 8785 (JCS), for signing

let json = to_string(&Point { x: 1, y: 2 });       // Ok("{\"x\":1,\"y\":2}")
let p = from_string::<Point>("{\"x\":1,\"y\":2}"); // Ok(Point { x: 1, y: 2 })
```

### core:cbor

CBOR (RFC 8949) uses the same serde model as JSON, so any JSON-serializable type
works unchanged. See [`core:cbor`](./stdlib-core-cbor.md).

```wado
use { to_bytes, from_bytes, to_bytes_canonical } from "core:cbor";

let enc = to_bytes(&Point { x: 1, y: 2 });   // preferred (shortest) encoding
let dec = from_bytes::<Point>(enc);          // variation-tolerant decode
let sig = to_bytes_canonical(&p);            // deterministic, for COSE/CWT
```

### Other Core Modules

- [`core:jsonc`](./stdlib-core-jsonc.md) — reads JSON with comments and
  trailing commas, and edits it by JSON Pointer with the comments kept
- [`core:args`](./stdlib-core-args.md) — command-line argument parsing via serde
- [`core:value`](./stdlib-core-value.md) — dynamic, format-agnostic value, for
  data whose shape no struct can state; `from_value` decodes one into a type,
  `merge` layers one over another
- [`core:base64`](./stdlib-core-base64.md) — base64 encoding and decoding
- [`core:digest`](./stdlib-core-digest.md) — cryptographic hashes and HMAC (SHA-256, SHA-384)
- [`core:deflate`](./stdlib-core-deflate.md) — DEFLATE compression, raw or in
  the zlib and gzip formats
- [`core:simd`](./stdlib-core-simd.md) — Wasm 128-bit SIMD, incl. Relaxed SIMD
- [`core:linear`](./stdlib-core-linear.md) — `LinearArray<T: AnyBits>`, plain
  data in linear memory outside the GC heap, freed where it drops; a
  synchronous import's `list<T>` of numbers is a `&ListView<T>`, which a
  `List<T>` converts to by copying and a `&LinearArray<T>` by lending its block;
  `LinearBuffer` reads a `Stream<u8>` into linear memory as far as a parser asks;
  `LinearArray64<T>` holds past 4 GiB, in the module's own memory of 64-bit
  addresses (`memory64`), and copies to and from a `LinearArray<u8>`
- [`core:url`](./stdlib-core-url.md) — WHATWG URL parsing
- [`core:uri`](./stdlib-core-uri.md) — RFC 3986 URIs and URI references as
  identifiers, any scheme: parse, resolve a reference against a URI, write back
- [`core:prng`](./stdlib-core-prng.md) — seedable, reproducible pseudo-randomness
  for simulation: `Rng`, `VectorRng`, and the keyed `Squares64`
- [`core:secure_random`](./stdlib-core-secure_random.md) — unpredictable
  randomness from `wasi:random`: `bytes`, the `token_*` generators,
  `with_buffered`, and `seed()` for `core:prng`
- [`core:uuid`](./stdlib-core-uuid.md) — UUID v4 / v7
- [`core:temporal`](./stdlib-core-temporal.md) — date/time on the TC39 Temporal
  model (`Instant`, `ZonedDateTime`, `Duration`, `Plain*`)
- [`core:log`](./stdlib-core-log.md) — structured logging and tracing (levels, fields, spans, sinks)
- [`core:router`](./stdlib-core-router.md) — HTTP path router
- [`core:http_client`](./stdlib-core-http_client.md) — HTTP client over
  `wasi:http`: an `HttpClient` per origin, streamed bodies, trailers, and
  Server-Sent Events
- [`core:icu`](./stdlib-core-icu.md) — Unicode character properties, as code
  point ranges or per character; `Locale`, whose methods map case
  (`tr.uppercase(s)`); `Collator`, which compares strings the way a locale
  sorts them; `graphemes`, a string's user-perceived characters; and the
  normalization forms, such as `nfc`
- [`core:kiln`](./stdlib-core-kiln.md) — Kiln IDL host bindings
- [`core:benchmark`](./stdlib-core-benchmark.md) — benchmark timing/throughput utilities
- [`core:fuel`](./stdlib-core-fuel.md) — `measure`, the fuel (Wasm instructions,
  each priced near its time) a region of a test ran, under
  `wado test --report-fuel`
- [`core:eval`](./stdlib-core-eval.md) — compile and run a program from source
  under `wado run`, `wado test` or `wado serve`, for testing code generators

### WASI

[WASI Standard Library Reference](./stdlib-wasi.md): `wasi:cli`, `wasi:random`,
`wasi:clocks`, `wasi:http`, `wasi:filesystem`, `wasi:sockets`, `wasi:tls`.

[`wasi:webgpu`](./stdlib-wasi-webgpu.md) has a reference of its own: GPU compute
and offscreen rendering, and a host of its own in `wado run-webgpu`.

## See Also

- [Language Specification](./spec-overview.md) - Full language specification
