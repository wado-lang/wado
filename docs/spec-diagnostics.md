# Diagnostics

A diagnostic is a message the compiler reports about a program. An error stops
the compilation. A warning does not: the program compiles and means what the
rest of the specification says. An info is milder than a warning, for code that
is not yet wrong, and `--log-level info` shows it. A lint is a check the
compiler runs on code it accepts, and it reports a warning or an info.

A [remark](#remarks) is not a diagnostic. It tells whoever writes the program
what the optimizer left, and says nothing about whether the program is correct.

Whether a diagnostic is reported never depends on the optimization level or on
what the program's entry points reach. A compilation judges every function and
global of its entry module, called or not, and what that module reaches. A
compilation for the `test` world judges each module it loads from the entry's
package that way, and every file `wado test` discovers is
[an entry or loaded by one](./spec-testing.md#test-discovery), so it judges the
whole package. Where the compiler falls short of this, the shortfall is a known
gap in [WEP: Diagnostics Judge the Source as Written](./wep-2026-12-02-whole-program-diagnostics.md).

[`#[allow(...)]`](./spec-attributes.md#allow) waives a lint. A lint reports
only in [the modules of the package](./spec-packages.md#the-modules-of-a-package)
being compiled, never in the standard library or another package such as a
dependency, and never in a
[`#![generated]`](./spec-attributes.md#generated) module: its generator, not
whoever compiles it, is the one who could fix it.

Every compiling subcommand of `wado` takes three flags that choose where the
lints report. They set one value, so the last one given wins:

- `--lint`: the rule above. It is the default.
- `--lint-generated`: `#![generated]` modules too, for a generator's author.
- `--no-lint`: nowhere. A run that wants only errors skips the passes only the
  lints need.

The lints are:

| Lint                                                       | Reports                                                                         |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------- |
| [`shadowed_name`](#the-shadowed_name-lint)                 | a binder that takes a name already reaching a known symbol                      |
| [`self_by_value`](#the-self_by_value-lint)                 | a by-value `self` on a type every value of which is copyable                    |
| [`self_comparison`](#the-self_comparison-lint)             | a comparison of an expression with itself                                       |
| [`float_literal_pattern`](#the-float_literal_pattern-lint) | a pattern naming one float other than a zero, an infinity or a NaN              |
| [`arithmetic_overflow`](#the-arithmetic_overflow-lint)     | constant integer arithmetic that wraps, or a constant shift amount out of range |
| [`unconditional_trap`](#the-unconditional_trap-lint)       | an integer division or remainder that always traps                              |
| [`hex_suffix_lookalike`](#the-hex_suffix_lookalike-lint)   | a hex literal ending in `_f16`, `_bf16`, `_f32` or `_f64`                       |
| [`binding_free_let_else`](#the-binding_free_let_else-lint) | a `let … else` whose pattern binds no name                                      |
| [`undecided_effects`](#the-undecided_effects-lint)         | a trait head that writes no `with` clause                                       |
| [`undeclared_effects`](#the-undeclared_effects-lint)       | an `#[ambient]` in a program                                                    |
| [`unhandled_operation`](#the-unhandled_operation-lint)     | a handler scope that leaves out part of a resource family its body reaches      |
| [`dead_code`](#the-dead_code-lint)                         | an unused or test-only free function or global                                  |
| [`unused_imports`](#the-unused_imports-lint)               | a `use` bringing in a name its module never refers to                           |
| [`unused_variables`](#the-unused_variables-lint)           | a variable or parameter nothing reads                                           |
| [`unused_must_use`](#the-unused_must_use-lint)             | a statement discarding a value of a `#[must_use]` type, such as a `Result`      |
| [`unused_effects`](#the-unused_effects-lint)               | an entry of a `with` clause that nothing in the body needs                      |
| [`stale_reference`](#the-stale_reference-lint)             | a use of a closure or a slice after a write to what it was made from            |
| [`lent_write`](#the-lent_write-lint)                       | a write that may reach what is lent of a `Shared` or a `global`                 |
| [`unportable_import`](#the-unportable_import-lint)         | an import of a module the host the component is built for lacks                 |

## The `shadowed_name` Lint

A binder that takes a name already reaching a known symbol is legal and warns.
Every binder counts: a `let`, a parameter, a closure parameter, a type
parameter, a pattern binding, a local item. So does every kind of symbol, in
any namespace: a function, a global, a type, a trait, a case, an outer binding.
Two binders are exempt: one whose value derives from the name it takes, which
[Variable Scoping](./spec-expressions.md#variable-scoping) already sanctions,
and a closure parameter taking a local's name, below.

<!-- {"fixture":"spec_lexical_shadowed_name.wado"} -->

```wado
fn draw(Point: i32) { }        // warns: `Point` shadows the struct of the same name
fn keep<i32>(v: i32) { }       // warns: `i32` shadows the builtin type of the same name

test {
    let println = 1;           // warns: `println` shadows the function of the same name
    assert println == 1;
}
```

Where the shadowing is deliberate, mark the binder:

<!-- {"fixture":"spec_lexical_shadowed_name_allow.wado"} -->

```wado
fn twice(#[allow(shadowed_name)] String: i32) -> i32 { return String * 2; }

test {
    assert twice(21) == 42;
}
```

A closure parameter may take the name of a local binding without a warning: a
`let`, a parameter or a pattern binding in scope where the closure is written.
The parameter receives its value as an argument, often the very local it
shadows, as in `emit(w, |w| …)`. The name of a declaration still warns.

<!-- {"fixture":"shadowed_name_closure_param.wado"} -->

```wado
test {
    let w = 3;
    assert twice(w, |w| w + 1) == 8;                            // no warning: `w` is a local
    let item = 5;
    assert twice(item, |item| twice(item, |item| item)) == 20;  // no warning either
    assert twice(1, |len| len) == 2 + len(0);                   // warns: `len` is a function
}
```

A bare name in a pattern always binds
([Patterns](./spec-patterns.md#pattern-syntax)), so a pattern binding that takes
the name of a `global` warns like any other binder.

The derivation is read off the binder's own source, not off the `let` keyword,
and holds at any scope. `let x = x + 1` under an `if`, `if let Some(x) = x` and
`while let Some(x) = x` are all exempt; `if let Some(x) = y` warns. A match arm
is not exempt. Its scrutinee stays in scope across every arm, so
`match x { Some(x) => … }` gives one name two meanings side by side.

A binder shadows only what is in scope where it is written. A name binds after
the expression it binds from, and reaches only what the construct carries it to.
So an `if let` binding is not in scope in the `else`, and the alternatives of an
or-pattern bind one set of names rather than shadowing each other.

## The `self_by_value` Lint

The `self_by_value` lint warns about a method that takes `self` by value on a
type every value of which is copyable, whatever its kind: a struct, a variant,
an enum, a flags type, a newtype, a primitive, or a generic type under
parameters that admit no affine argument (`impl Pair<i32>`, `impl<T> Pair<T>`).
A [by-value `self`](./spec-memory.md#method-receiver-self-by-value) is copied
when its type is copyable, so each call of such a method copies its receiver,
and `&self` reads the same value without the copy.

An `impl` with an `affine` parameter is exempt, since an instance with an affine
argument moves through the same declaration, and so is a trait's method, whose
receiver the trait decides. `#[allow(self_by_value)]` on the method or on its
`impl` waives the lint where the copy is meant.

<!-- {"fixture":"self_by_value_allowed.wado"} -->

```wado
impl Point {
    #[allow(self_by_value)]
    fn first(self) -> i32 { return self.x; }
}

export fn run() {
    let p = Point { x: 1, y: 2 };
    assert p.first() == 1;
    assert p.second() == 2;
    assert p.total() == 3;
    assert Cell { value: 7 }.into_value() == 7;
}
```

## The `self_comparison` Lint

The `self_comparison` lint warns about a comparison whose two operands are the
same expression, where evaluating that expression twice cannot answer
differently. It performs no effect and writes nothing: it assigns nothing, takes
no `&mut`, and calls only declared functions, and methods that do not take
`&mut self`. No call in it is handed a value reaching a `&mut`: one the value is
or holds at any depth, or one a function, resource or signal it holds may
capture. Such a comparison has one answer on every type, because the laws of
[`Eq`](./spec-standard-traits.md#eq---equality) and
[`Ord`](./spec-standard-traits.md#ord---ordering) make both reflexive:
`x == x`, `x <= x` and `x >= x` are true, and `x != x`, `x < x` and `x > x` are
false. In a chain, each adjacent pair is one comparison. A `#line` is the line
it is written on, so two on different lines are not the same expression.

On a float the warning adds that a NaN is tested with `is_nan()`, since `x != x`
is the NaN test other languages teach.

Rationale: [WEP: One Order per Type](./wep-2026-09-23-comparison-traits.md).

## The `float_literal_pattern` Lint

The `float_literal_pattern` lint warns about a pattern that names one float,
since a rounding step can miss it: a float literal, an integer literal on a
float, a primitive's limit, a range that takes one float, or a constant whose
type is or holds a float. A zero, an infinity and a NaN are exempt where the
compiler knows the value, which it does for a literal and a primitive's limit.
A constant's value shows only when the match runs, so a constant always warns.
[Float Patterns](./spec-patterns.md#float-patterns) gives the examples.

Rationale: [WEP: Float Literal Patterns](./wep-2026-10-11-float-literal-patterns.md).

## Constant Integer Arithmetic

Two lints read integer arithmetic whose result its literals already decide.

A _constant operand_ is an integer or byte literal, a negated integer literal,
any of these cast with `as` such as `-128 as i8`, or a `+`, `-`, `*` or unary
`-` whose operands are themselves constant operands. Each has the type the
expression has, so `200 as u8 + 100` is computed in `u8`. A cast of any other operand converts a
value, so it is not a constant operand.

### The `arithmetic_overflow` Lint

The `arithmetic_overflow` lint warns about two cases:

- A `+`, `-`, `*` or unary `-` whose operands are constant operands, and whose
  exact result lies outside its type. It wraps, as
  [Overflow and Division by Zero](./spec-expressions.md#overflow-and-division-by-zero)
  says, and the warning names the value it wraps to.
- A `<<` or `>>` whose amount is a constant operand that is negative or not
  below the bit width. The amount is taken modulo the width, so `1 << 33` on an
  `i32` shifts by 1. The left operand may be anything.

Only the innermost overflowing operation is reported. The operations around it
are not, since the wrapped value is no longer a constant operand.

<!-- {"fixture":"lint_arithmetic_overflow.wado"} -->

```wado
test "wraps" {
    assert 200 as u8 + 100 as u8 == 44;
    assert 0 as u32 - 1 == 4294967295;
    assert 2147483647 * 2 == -2;
    assert -(-128 as i8) == -128;
    assert b'\xC8' + 100 == 44;
    assert 1 << 33 == 2;
    let x = builtin::black_box(1 as u8);
    assert x << 9 == 2;
}
```

### The `unconditional_trap` Lint

The `unconditional_trap` lint warns about an integer `/` or `%` that traps
whatever the program does before it:

- Its divisor is a constant operand equal to zero. The dividend may be anything.
- It is a signed `/` whose dividend is the type's `MIN` and whose divisor is
  `-1`, both constant operands. The quotient overflows, so `div_s` traps.

A float `/` or `%` never traps, so neither is reported.

<!-- {"fixture":"lint_unconditional_trap.wado"} -->

```wado
#[expect_trap]
test "divides by zero" {
    let x = builtin::black_box(10);
    let _ = x / 0;
}
```

## The `hex_suffix_lookalike` Lint

The `hex_suffix_lookalike` lint warns about a hex literal whose last
`_`-separated group is `f16`, `bf16`, `f32` or `f64` in any case. Those are hex
digits, so the literal is an integer, as it is in Rust, but it reads as a float
type. A float is written as a cast, `0xFF as f16`, and the integer without the
`_`, `0xFFF16`.

<!-- {"fixture":"lint_hex_suffix_lookalike.wado"} -->

```wado
test "a hex literal ending in a float type name warns" {
    assert 0xff_f16 == 0xFFF16;
    assert 0x1_F32 == 0x1F32;
    assert 0x2_bf16 == 0x2BF16;
}
```

## The `binding_free_let_else` Lint

The `binding_free_let_else` lint warns about a `let … else` whose pattern binds
no name. Such a statement only tests its value, and an `if` says that plainly:
`if v != LIMIT { … }` rather than `let == LIMIT = v else { … }`.

<!-- {"fixture":"lint_binding_free_let_else.wado"} -->

```wado
fn at_limit(v: i32) -> bool {
    let == LIMIT = v else { return false; };
    return true;
}

test {
    assert at_limit(builtin::black_box(3)) && !at_limit(builtin::black_box(4));
}
```

## The `undecided_effects` Lint

The `undecided_effects` lint reports a trait head that writes no `with` clause,
which [The Trait Head](./spec-effects.md#the-trait-head) leaves open. A `pub`
trait warns, and a file-private or `internal` one reports an info. Waive it
while the decision is pending.

<!-- {"fixture":"effect_trait_head_undecided.wado", "assert": false} -->

```wado
pub trait Undecided {
    fn next(&mut self) -> i32;
}

#[allow(undecided_effects)]
pub trait Deciding {
    fn next(&mut self) -> i32;
}

trait Private {
    fn next(&mut self) -> i32;
}

pub trait Settled with () {
    fn next(&mut self) -> i32;
}
```

`Undecided` warns, `Private` reports an info, and `Deciding` and `Settled`
report nothing.

## The `undeclared_effects` Lint

The `undeclared_effects` lint warns about each
[`#[ambient]`](./spec-attributes.md#ambiente-) a program writes, on a function,
a method or a global. The attribute hides an effect from every caller, which
the effect system otherwise never allows, so only the standard library is meant
to write one. A lint never reports in the standard library.

<!-- {"fixture":"effect_attribute_outside_stdlib_warns.wado", "assert": false} -->

```wado
#[ambient(InsecureSeed)]
fn seeded() -> i32 {
    return draw() + 6;
}
```

> Provisional: the rule stands until use cases show where the attribute
> belongs outside the standard library. It may become an error, or admit some
> uses without a warning.

## The `unhandled_operation` Lint

A family of resources under `extends` is
[one effect](./spec-effects.md#implied-resources), so a signature holding one
member says nothing of which members its body calls. A handler answers only the
operations its own resource declares. A test double for the family must handle
each member whose operations the code under test reaches, and the signature does
not say which.

The `unhandled_operation` lint warns at a `with … => … do` block whose body
reaches an operation of a resource in the family of one it handles, where no
handler installed by the block or by a block around it in the same body answers
it. The body reaches what it calls, and what each function it calls reaches,
transitively, past the handlers they install themselves. Such a call passes the
double by, to the next handler out or to the host.

<!-- {"fixture":"effects_handler_scope_leaves_out_family_member.wado", "assert": false} -->

```wado
// `tag` is `EventTarget`'s, which `with Node` holds through the family.
fn describe(n: Node) -> String with Node {
    return `${n.name()}:${n.tag()}`;
}

#[allow(dead_code)]
fn leaves_out() -> String {
    with Node => &Mock {} do {                            // warns: `EventTarget`
        return describe(Node::backed_by(Mock {}));
    }
}

fn both() -> String {
    with EventTarget => &Mock {}, Node => &Mock {} do {
        return describe(Node::backed_by(Mock {}));
    }
}
```

A handler installed by a caller is out of the lint's sight, so a block relying
on one warns. Waive it there.

Rationale:
[WEP: Resources Are Held Only by `with`](./wep-2026-11-17-resources-held-by-with.md).

## The `dead_code` Lint

The `dead_code` lint warns about a free function or a global that its package
does not use, from any of its modules.

The package's entries are the modules its `wado.toml` declares: `lib` and each
`[world]` entry. Its production code is what the entries reach by `use`. Every
other module of the package is test code: test files, and helpers only they
import.

An item is used when one of these roots reaches it:

- What an entry offers: its `pub` and `export` items, the default bodies of
  its `pub` traits, and what it re-exports with `pub use`. A `pub` item of any
  other module is not a root, since only an entry's are offered beyond the
  package. Neither is an `internal` item.
- An `export` function in any module, since any module may be compiled as an
  entry of its own, as `wado run` runs a script.
- A function of an entry whose name a world export names, so a misdeclared
  entry point (`fn run()` without `export`) reaches the world's check rather
  than this lint.
- A method. A method is not itself reported, and a free function that only a
  method calls counts as used.
- A struct field default, an associated constant's value, and the default body
  of an `interface` or `resource` operation.

An impl beyond the package may inherit an offered trait's default body, so the
body is used though every impl in the package overrides it. Any other trait's
default body counts as reached only where a call lands on it, so a function
that only an unreached one calls is unused.

An item the roots do not reach is reported one of two ways:

- Reached from a `test` block: "only used by tests", for production code. Test
  code exists to be reached from tests, so it reports nothing. Compiling for
  the test world omits this warning too, since there those tests are what the
  item is for.
- Reached from nothing: "never used".

`wado check` given a package, or given nothing inside one, decides the lint
over the whole package. A compilation of one file loads only what that file
reaches, so it decides what it can see: every `pub` item counts as used, and
so does every `internal` one, since a module it did not load may use it. A
`pub` or `internal` trait's default bodies count as used with them.

Rationale: [WEP: Unused Diagnostics](./wep-2026-05-16-unused-diagnostics.md).

## The `unused_imports` Lint

The `unused_imports` lint warns about a name a `use` brings in that its module
never refers to. One `use` can bring in several names, and each is reported on
its own, where the `use` binds it.

<!-- {"fixture": "unused_import.wado", "assert": false} -->

```wado
use { println, eprintln, eprint, Stdout, Stderr } from "core:cli";
use { Stdin, Stdin::{read_via_stream} } from "wasi:cli";
use traits from "./sub/unused_import_traits.wado";
use parts from "./sub/unused_import_parts.wado";
use { part } from "./sub/unused_import_parts.wado";
use { TreeMap as Map, TreeSet } from "core:collections";
use json from "core:json";
use base64 from "core:base64";
use cbor from "core:cbor";
use { to_bytes } from "core:cbor";
use { Doubled, Halved, Half } from "./sub/unused_import_traits.wado";
pub use { to_string } from "core:json";
#[allow(unused_imports)]
use { from_string } from "core:json";

#[ambient(Stderr)]
fn quiet() {
    eprint("");
}

export fn run() with Stdout {
    quiet();
    let m = Map::<i32, i32>::new();
    let half = Half { n: 2 }.halved();
    let bytes = to_bytes(&half).unwrap().len();
    let whole = match part() {
        parts::Whole(n) => n,
        _ => 0,
    };
    println(`${m.len()} ${json::to_string(&21.doubled()).unwrap()} ${half} ${bytes} ${2.tripled()} ${whole}`);
}
```

A name is used when a reference written in the module resolves through it. Two
imports of one declaration are two names, and each is used only where it is
written. Beyond that:

- A trait's methods are candidates only where the trait is in scope, so an
  import putting a trait in scope is used where one of the module's calls
  dispatches to a method the trait declares or implements: `Doubled` for
  `doubled`, and the namespace `traits` for `tripled`. `Halved` stays unused:
  `halved` here is `Half`'s own method.
- An effect named in `#[ambient(…)]` is used there, here `Stderr`, and so is an
  interface a world declaration imports or exports.
- A namespace import is used where the module spells it: naming a member
  through it, or qualifying a case, as `parts` does. `cbor` stays unused:
  `to_bytes` reaches its member by an import of its own.
- An interface import with functions (`Stdin::{read_via_stream}`) brings in
  the functions alone, and each is reported on its own. The interface is a
  name only where imported by itself, as `Stdin` is here.

A `pub` or `internal` `use` re-exports what it names, and an `export use`
publishes it, so neither is reported: its users are the modules that import it.

Rationale: [WEP: Unused Diagnostics](./wep-2026-05-16-unused-diagnostics.md).

## The `unused_variables` Lint

The `unused_variables` lint warns about a variable or parameter that nothing
reads. Every binder of a value counts: a `let`, a function or closure
parameter, and a pattern binding.

Some parameters are not reported, because their names are not the function's
own to choose, or nothing could read them:

- A parameter of a method that a trait or an interface declares. The
  declaration names the parameters of every implementation. That covers the
  trait's default body, a method of an `impl` of it, and an effect handler's
  operation.
- A parameter of an `export` function. The component boundary names it, often
  through a world, such as `handle` in `wasi:http/service`.
- A parameter of a function without a body.

The locals and closures of these functions are reported as anywhere else, and
so is a method of an inherent `impl`, whose signature is its own.

A name used only as the target of an assignment is not read. That covers `=`, a
destructuring assignment, and a compound assignment such as `+=`, whether they
write the name itself or a field of the value it holds (`p.x = 1`). Such a
variable warns that it is assigned to, but never read.

Some writes read the name as well:

- An index assignment (`xs[0] = 1`) calls `index_assign`, which reads the value
  it indexes: a bounds check, or whatever an `impl IndexAssign` does.
- A write to a name lent by `&mut` lands in the place it was lent.
- A write to an affine value is read by its drop.

<!-- {"fixture":"spec_diagnostics_unused_variables.wado"} -->

```wado
fn first(a: i32, b: i32) -> i32 {   // warns: `b` is never used
    return a;
}

trait Shape {
    fn scaled(&self, by: i32) -> i32;
}

impl Shape for Point {
    fn scaled(&self, by: i32) -> i32 {  // no warning: `Shape` names `by`
        return self.x;
    }
}

test {
    let unread = 1;                       // warns: never used
    let mut total = 0;                    // warns: assigned to, but never read
    total += first(1, 2);
    let _kept = 2;                        // starts with `_`: no warning
    let { x, y } = Point { x: 1, y: 2 };  // warns: write `y: _`
    assert x == 1;
    assert Point { x: 3, y: 4 }.scaled(2) == 3;
}
```

A name that starts with `_` is never reported, which is how to keep a binding
on purpose. A struct pattern's `{ y }` binds the field's own name, so `_y` would
name another field. Write `y: _` there instead, or leave the field to `..`.

The alternatives of an or-pattern bind one variable, so `A(n) | B(n)` is read
when either `n` is.

Rationale: [WEP: Unused Diagnostics](./wep-2026-05-16-unused-diagnostics.md).

## The `unused_must_use` Lint

The `unused_must_use` lint warns about a statement that discards a value whose
type is [`#[must_use]`](./spec-attributes.md#must_use). `Result` is one, and
discarding it loses the error.

<!-- {"fixture":"spec_must_use.wado", "assert": false} -->

```wado
fn sync() -> Result<(), String> {
    save();              // warns: the error is lost
    let _ = save();      // discarded on purpose
    save()?;             // handled: the caller gets it
    return Ok(());
}
```

`let _ = …` discards a value on purpose, and the lint accepts it.

A block, `if` or `match` whose value nothing takes discards what its branches
leave, so the lint reports the branch's own expression. It does the same for the
value a `break` hands such a labeled block, and for the update of a C-style
`for`. Where something takes the value, the branches discard nothing, whether or
not the last statement ends in `;`.

Reading a place is not reported, since the value stays there: a variable, what a
[projection](./spec-functions.md#projections) lends, or a field or an element of
either. A part of a temporary, as in `save_both().0;`, is lost with the
temporary, so it is reported.

A generic body is judged as it is written, so a value of type `T` is not
reported.

## The `unused_effects` Lint

> Not yet implemented: no entry is reported yet.

The `unused_effects` lint warns about an entry of a function's `with` clause
that nothing in its body needs: no call, operation or installed handler demands
it or anything it implies, or another entry of the clause already implies it
(`Stream` beside `Stdout`, see
[Implied Resources](./spec-effects.md#implied-resources)). A callee is read by
the clause it writes, so the lint judges each function alone.

Some entries are not reported, because the body cannot judge them:

- The clause of a trait method, which binds every implementation, and an
  operation of an `interface` or a `resource`.
- An effect parameter (`E`, `_`), whose members are unknown.
- An `#[ambient]` argument, which waives a declaration rather than making one.

A `pub` or `export` function is reported like any other.

Rationale: [WEP: Effect Edits](./wep-2026-12-05-effect-edits.md).

## The `stale_reference` Lint

The `stale_reference` lint warns at a use of a closure or a slice after a write
to what it was made from, and names the write. The two and the write are in one
body: what a callee writes stays silent.

A closure [copies the variables it reads](./spec-functions.md#capture), so the
lint warns where a closure bound by a `let` is called or lent after such a
variable was written. Every write counts: an assignment to the variable or a
part of it, a `&mut` of it such as a `&mut self` call takes, and a use of a
closure that writes it. It warns as well where one call is passed both a closure
that writes a variable and another that only reads it: the callee runs both, and
the second keeps the value from before the call.

<!-- {"fixture":"spec_diagnostics_stale_closure.wado"} -->

```wado
test {
    let mut xs = [1] as List<i32>;
    let length = || xs.len();
    xs.push(2);
    assert length() == 1;  // warns: `xs` was copied before the push
}
```

A slice, a string view or an iterator
[shares the storage](./spec-types.md#slice-semantics) of the sequence it was
taken from. The lint warns where one bound by a `let` is read after a write to
that sequence, since what it reads then is unspecified. As for a closure, every
write counts.

The lint is best effort and promises to find nothing, so no program is refused
over it.

Rationale: [WEP: Second-Class References](./wep-2026-12-22-second-class-references.md).

## The `lent_write` Lint

The `lent_write` lint warns at a write that may reach a place in a
[shared cell](./spec-memory.md#shared-cells) or in a `global` while that place
is [lent](./spec-memory.md#lending). What the program then sees is unspecified.
A write that certainly reaches it is an error instead.

<!-- {"fixture":"spec_diagnostics_lent_write.wado"} -->

```wado
fn first(xs: &List<i32>, emptied: fn()) -> i32 {
    emptied();
    return xs[0];
}

test {
    let cell = Shared::new([1, 2] as List<i32>);
    let clear = || cell.value = [];
    if cell.value.len() > 2 {
        first(&cell.value, clear);  // warns: `clear` writes what `first` is lent
    }

    let xs = cell.value;
    assert first(&xs, clear) == 1;  // a copy is lent, which `clear` does not reach
}
```

The whole program is judged: a call writes what every function it may run
writes, and lending by `&mut` counts as a write.

- Two cells holding values of different types are apart, and so are two fields.
  Two cells of one type may be one, unless one of them was made in the function
  and nothing else holds it yet.
- Calling a function value may run any function or closure of its type.
- Where the component has an `export async fn`, a call that suspends may let
  another task run any of its exports. A command runs once, and the tests run
  one at a time, so neither has another task.
- What a call that never returns writes does not count, since nothing after the
  call reads the place.

To fix a warning, lend less, or for a shorter time: hand over the cell and lend
from it where the value is read, or lend a copy. Where the write never happens
while the place is lent, `#[allow(lent_write)]` on the function or the module
waives the warning.

Rationale: [WEP: Second-Class References](./wep-2026-12-22-second-class-references.md#a-cell-or-a-global).

## The `unportable_import` Lint

Some standard library packages work only on a `wado` host, which links imports
no other host supplies. Each binding module of the package says which host it
needs with `#![wado_host_bound(…)]`:

| Host        | Runs the component                                | Packages                                      |
| ----------- | ------------------------------------------------- | --------------------------------------------- |
| `runtime`   | `wado run`, `wado test`, `wado serve`, `wado exe` | `core:process`, `core:message`, `core:worker` |
| `toolchain` | `wado run`, `wado test`, `wado serve`             | `core:eval`                                   |

The `unportable_import` lint warns when a component built for a host that
lacks such a module imports it. Only what the component imports counts: a
`use` nothing calls through does not warn, and a dependency that imports the
module does. The warning sits at the `use` that leaves the package for the
module, or for the dependency that reaches it. `wado compile` and `wado build`
build for any host, so they warn on both. `wado exe` warns on `core:eval`
alone. `wado run`, `wado test`, `wado serve` and a test-world compile never
warn. `wado check` and the editor build nothing, so they do not run it.

`#[allow(unportable_import)]` on the `use`, or `#![allow(unportable_import)]`
on the module, waives it, as for a component that only ever runs under `wado`.

## Remarks

A remark tells whoever writes the program, a coding agent first of all, what
the optimizer left at one place in the source: a cost it could not remove, or a
marker that does not hold there. It says where and why, and what to change where
a change is known. Not every remark can be acted on: some copies are ones the
program needs.

`--log-level info` shows remarks, each under a `remark:` prefix. They depend on
the optimization level, since they report what is left after optimization. They
cover the modules of the package being compiled, never the standard library or
a dependency.

The remarks are:

| Remark                                                | Reports                                                          |
| ----------------------------------------------------- | ---------------------------------------------------------------- |
| [A surviving copy](#a-surviving-copy)                 | a value copy still made at run time                              |
| [A constant computed late](#a-constant-computed-late) | a block or a call that computes a constant at run time           |
| [An undecided parameter](#an-undecided-parameter)     | a branch a compile-time parameter should have decided            |
| [A needless `vouched`](#a-needless-vouched)           | a `vouched` that removes no check                                |
| [A contradicted rare path](#a-contradicted-rare-path) | a `cold_path()` or a `?` whose path the profile says is not rare |

What the compiler decides for itself, such as reaching a limit of its own, is
no remark. That is a [developer trace](./compiler.md#output). Nor is a mistake in
how a build is run, which is a warning: a
[profile out of date](./spec-pgo.md#rarity) is one.

### A Surviving Copy

Assigning, passing or returning a value copies it, and the optimizer removes the
copies nothing can observe. One that stays is remarked at the statement making
it.

<!-- {"fixture": "remark_list_copy.wado", "assert": false} -->

```wado
use { println, Stdout } from "core:cli";

export fn run() with Stdout {
    let a: List<i32> = [1, 2, builtin::black_box(3)];
    let mut b = a;
    b.push(4);
    println(`${a.len()} ${b.len()}`);
}
```

```text
remark: a copy of `Array<i32>` survives optimization
```

`a` is read after `b` changes, so the program needs this copy. A copy it does not
need goes away by lending the value with `&`, or by giving it away with `move`.

A [destructuring assignment](./spec-expressions.md#destructuring-assignment) that copies where it could
have moved adds a `note:` saying what stopped the move.

### A Constant Computed Late

A block or a call whose result is a constant is computed by the compiler. One
still computed at run time is remarked with what stopped the compiler: the
functions that still run there, a write to a global, or a call it cannot run.

<!-- {"fixture": "remark_const_region_blames_formatter.wado", "assert": false} -->

```wado
use { println, Stdout } from "core:cli";

export fn run() with Stdout {
    let w = 1024;
    let h = 768;
    println(`mandelbrot ${w}x${h}, scale=${3.5}`);
}
```

The template is remarked, naming the function that formats `3.5`. Where the
compiler finds no cause to name, there is no remark.

### An Undecided Parameter

A branch on a [compile-time parameter](./spec-attributes.md#param--paramfrom_env----paramname--)
is decided when the program is compiled, and the code it rules out is dropped.
A branch still decided at run time is remarked, naming the parameter, and the
global it is read through if there is one.

<!-- {"fixture": "remark_param_gate.wado", "assert": false} -->

```wado
use { println, Stdout } from "core:cli";

#[param(name = "log.level")]
global LOG_LEVEL: String = "trace";

fn is_trace(s: String) -> bool {
    if s == "trace" {
        return true;
    }
    return false;
}

export fn run() with Stdout {
    if is_trace(builtin::black_box(LOG_LEVEL)) {
        println(`tracing`);
    }
}
```

```text
remark: compile-time parameter `log.level` is still read here, so this branch is decided at run time; the code it guards was not stripped
```

### A Needless `vouched`

A call marked `vouched` skips its contract check. Where the optimizer removes the
check without the marker, the marker is remarked, and may be dropped. Only a
build under `-f contract-checks` can tell, since no other build has the check to
remove.

<!-- {"fixture": "remark_vouched_redundant.wado", "assert": false} -->

```wado
fn sum(xs: &List<i32>) -> i32 {
    let mut total = 0;
    for let i of 0..<xs.len() {
        total += vouched xs[i];
    }
    return total;
}
```

```text
remark: `vouched` removes no check here: the optimizer removes this call's contract check without it
```

### A Contradicted Rare Path

`builtin::cold_path()` marks its path as rare, and `?` marks its failure path so.
Where the [profile](./spec-pgo.md) ran such a path too often to be rare, the
profile overrides the marker, and the marker is remarked with both counts.

<!-- {"fixture": "pgo_cold_path_conflict.wado", "assert": false} -->

```wado
fn parse_digit(c: char) -> Result<i32, String> {
    if c < '0' || c > '9' {
        builtin::cold_path();
        return Err("not a digit");
    }
    return Ok(c as i32 - '0' as i32);
}
```

```text
remark: `cold_path()` marks this path rare, but the profile ran it once where the code around it ran 4 times, so it is neither unlikely nor cold; the profile overrides the marker
```

Rationale:
[WEP: Optimizer Remarks](./wep-2026-06-03-optimizer-remarks.md).

## Known Gaps

- The lints are built into the compiler, and run on every compilation. Whether
  they move to a separate tool such as `wado lint` is undecided.
- A constant operand is made of literals only. An immutable `global` or an
  associated constant such as `i32::MAX` is not one, even where its value is
  known before the program runs, so `i32::MAX + 1` is not reported.
