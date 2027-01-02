# Memory Model

A value is copied, and `&` lends one. Values are garbage-collected, so
a program writes no lifetimes and frees nothing. Beside them is linear memory,
bytes a program reaches by address.

## Value Semantics

Assignment, parameter passing, and return all perform a deep copy of the value. Primitives, structs, variants, `String`, and `List<T>` all follow this rule.

The copy stops at a [shared cell](#shared-cells): a copy of a cell is the same cell. A `Slice<T>` or a `StrSlice` is copied as the view it is, and [shares the storage](./spec-types.md#slice-semantics) of what it views.

A resource is a handle to something the host owns, not a Wado value, so it is never deep-copied. A value of an [affine type](./spec-affine.md) is moved, never copied.

<!-- {"fixture":"spec_memory_copy.wado"} -->

```wado
struct Point { x: i32, y: i32 }

let a = Point { x: 1, y: 2 };
let mut b = a;   // b is a deep copy of a
b.x = 10;        // does not affect a
assert a.x == 1;
```

In-place mutation through a parameter binding (field writes, method calls, index writes) operates on the callee's local copy and is not visible to the caller. To let the callee write the caller's value, [lend](#lending) it by `&mut`:

<!-- {"fixture":"spec_memory_values.wado"} -->

```wado
fn translate(p: &mut Point, dx: i32, dy: i32) {
    p.x += dx;   // visible to the caller, who lent `p`
    p.y += dy;
}

test {
    let mut p = Point { x: 1, y: 2 };
    translate(&mut p, 10, 20);
    assert p.x == 11 && p.y == 22;
}
```

A write must land in storage a variable holds. A by-value call's result, or any
other value no variable holds, is a temporary: a write into it would be
discarded with it, so it is a compile error. `get().a = 1` is refused;
`get_mut().a = 1` writes the place the
[projection](./spec-functions.md#projections) `get_mut` lends.

A plain use of a variable copies in meaning only. The compiler elides the copies
it can, so a program may rely on the value each expression denotes, and not on
how many copies were made to produce it. Two marks say that none is made: a
[`&` or `&mut`](#a-lend-never-copies) and a
[`move`](./spec-affine.md#the-move-operator).

A program never chooses where a value lives. There is no stack or heap to pick
between. A value needs no annotation to outlive its scope, because the garbage
collector keeps alive every value the program can reach.

A closure that outlives the scope that declared it needs no rule of its own: it
holds copies of what it captured. How a closure copies is in
[Closures Are Values](./spec-functions.md#closures-are-values).

A call across a component boundary copies its arguments and its result, so the
two components never share a value's storage. A resource crosses as a handle
([Type Mapping at Component Boundaries](./spec-components.md#type-mapping-at-component-boundaries)).

Rationale: [WEP: Value Semantics and Reference Retention](./wep-2026-01-12-value-semantics-and-retention.md).

## Lending

`&place` and `&mut place` lend a place: what they are handed to works on the
place itself, for as long as the syntax around them says. `&` lends it to be
read, and `&mut` to be read and written. A lend is no value and has no type of
its own, so there is nothing to store, no lifetime to write, and no reference
that could dangle.

The spelling alone says what happens to a variable:

| Written              | Means                           |
| -------------------- | ------------------------------- |
| `f(x)`               | `f` receives a copy             |
| `f(&x)`, `f(&mut x)` | `f` is lent `x`                 |
| `f(move x)`          | `f` receives `x`, which is gone |

### Where a Lend Stands

A lend is written where the syntax bounds how long it lasts:

- An argument, for the call. The parameter is declared `&T` or `&mut T`, and its
  default may be a lend too. A receiver leaves the marker out, and the method's
  `&self` or `&mut self` says it.
- The scrutinee of an `if let`, a `while let`, a `match` or a `matches`, for the
  arm ([Match Ergonomics](./spec-patterns.md#match-ergonomics)). A `let … else`
  and a destructuring `let` have no arm to end, and take a value.
- The iterable of a `for`, for the loop
  ([Semantics](./spec-control-flow.md#semantics)).
- A handler in a `with`, for its body
  ([Handlers](./spec-effects.md#handlers)).
- What a [projection](./spec-functions.md#projections) yields, for the use the
  caller makes of it. The projection's result is declared `&T` or `&mut T`.

Anywhere else a `&` is an error, and so is a `&T` in a type: a variable, a
field, an element, a type argument and a `return` hold values.

<!-- {"fixture":"spec_memory_lend_kept_rejected.wado"} -->

```wado
struct Point { x: i32, y: i32 }

export fn run() {
    let p = Point { x: 1, y: 2 };
    let r = &p;                      // Error: nothing bounds how long `r` lasts
    let ps: List<&Point> = [];       // Error: a `&` is no type of its own
    assert r.x == 1 && ps.is_empty();
}
```

State that has several holders is a [shared cell](#shared-cells). A closure
that writes a variable is lent it, which bounds the closure as a lend is
([Capture](./spec-functions.md#capture)).

### A Lent Name Is the Place

A name that was lent a place has the place's type. There is no dereference, and
`*` is no unary operator:

<!-- {"fixture":"spec_memory_lending.wado"} -->

```wado
fn bump(n: &mut i32) {
    n += 1;
}

fn bump_twice(n: &mut i32) {
    bump(&mut n);     // lent on
    bump(&mut n);
}

fn kept(p: &Point) -> Point {
    return p;         // a copy
}

test "a lent name is the place itself" {
    let mut x = 1;
    bump_twice(&mut x);
    assert x == 3;

    let mut p = Point { x: 1, y: 2 };
    let before = kept(&p);
    bump(&mut p.x);
    assert p.x == 2 && before.x == 1;
}
```

The name is used as the variable it stands for would be, with less allowed:

- Used plainly, it is copied.
- It is lent on by `&`, and by `&mut` only where it was lent by `&mut`.
- What was lent by `&` is
  [not written](./spec-expressions.md#variable-mutability). That ends at a
  [shared cell](#shared-cells), whose `value` is written whatever reached it.
- It is [not moved](./spec-affine.md#no-move-out-of-what-is-lent), since it is
  not the borrower's.

A `&mut` stands where a `&` is taken:

<!-- {"fixture":"spec_memory_lending.wado"} -->

```wado
fn read_value(n: &i32) -> i32 {
    return n;
}

test {
    let mut x = 10;
    assert read_value(&mut x) == 10;   // a `&mut` stands where a `&` is taken
}
```

A value no variable holds may be lent, a literal or a call's result. A write to
it is gone with it.

These rules are the same for every type. A `&mut` of an `i32` is the variable,
as a `&mut` of a `struct` is.

### A Lend Never Copies

What is lent is the place, whatever its type and at every optimization level. So
what a lend costs does not grow with the value:

<!-- {"fixture":"spec_memory_lend_copies_nothing.wado"} -->

```wado
variant Shape { Path(List<i32>), Empty }

fn points(shape: &Shape) -> i32 {
    return match shape {
        Path(xs) => xs.len(),
        _::Empty => 0,
    };
}

fn total(shapes: &List<Shape>) -> i32 {
    let mut n = 0;
    for let shape of &shapes {      // each element is lent
        n += points(&shape);        // and lent on
    }
    return n;
}

test {
    let shapes: List<Shape> = [Shape::Path([1, 2]), Shape::Empty];
    assert total(&shapes) == 2;
}
```

### A Place Written While It Is Lent

A variable is reached by its name alone, so the source decides what may be done
with it while a place in it is lent. While it is lent by `&mut`, nothing else
uses the place, a part of it or what holds it. While it is lent by `&`, nothing
writes one of them. Breaking the rule is a compile error:

<!-- {"fixture":"spec_memory_lend_exclusive_rejected.wado"} -->

```wado
export fn run() {
    let mut p = Point { x: 1, y: 2 };
    add_to(&mut p, &p);              // Error: one place, lent twice

    let mut found = Option::Some(p);
    if let Some(q) = &mut found {
        found = null;                // Error: `found` is lent until the arm ends
        q.x = 1;
    }

    let mut xs: List<i32> = [1, 2];
    for let x of &xs {
        xs.push(x);                  // Error: `xs` is lent until the loop ends
    }
}
```

- A call's lends start once every argument is evaluated. So `f(&mut x, x)` hands
  over a copy taken before, while `f(&mut x, &x)` and `f(&x, move x)` are
  errors. An [assignment](./spec-expressions.md#assignment) is lent its target
  once its value is evaluated.
- Two fields of one value are apart. Two elements are not, whatever their
  indexes, since a [projection](./spec-functions.md#projections) is lent the
  whole collection.
- A write in an arm's guard to what the arm binds is an error. A guard only
  tests the arm.
- Calling or lending a closure uses the variables it is lent, so one call is not
  lent two closures that write one variable.

<!-- {"fixture":"spec_memory_lending.wado"} -->

```wado
let mut line = Line { from: Point { x: 1, y: 2 }, to: Point { x: 3, y: 4 } };
add_to(&mut line.from, &line.to);  // two fields are apart
assert line.from.x == 4;

let mut x = 1;
set(&mut x, x + 1);                // `x + 1` is evaluated before `x` is lent
assert x == 2;
```

A [shared cell](#shared-cells) and a `global` are reached from anywhere, so a
write may come by a route the source does not show. Lending a place by `&mut`
counts as a write to it there and then, whether or not the borrower writes. A
write that the compiler finds certain to reach what is lent is an error, one
that a called function makes included:

<!-- {"fixture":"spec_memory_lend_elsewhere_rejected.wado"} -->

```wado
fn add(p: &Point, c: Shared<Point>) -> i32 {
    c.value.x += 100;
    return p.x;
}

test {
    let c = Shared::new(Point { x: 1, y: 2 });
    add(&c.value, c);                // Error: `add` writes what it is lent
    if let Point { x, .. } = &mut c.value {
        c.value.x = 5;               // Error: `c.value` is lent until the arm ends
        x = 1;
    }
}
```

A write that may reach what is lent, but not certainly,
[warns](./spec-diagnostics.md#the-lent_write-lint). What it does is unspecified:
a read through the lend sees the value from before or after the write, a write
through it may be lost or may win, and a projection may trap as it finishes. A
read by another route of what is lent by `&mut` sees the value from before or
after a write through the lend. No value is ever malformed.

Rationale: [WEP: Second-Class References](./wep-2026-12-22-second-class-references.md).

### Declared Storage

What a function with a body does with what it is lent is read from the body. A
declaration with no body states it with
[`#[storage(...)]`](./spec-attributes.md#storage).

## Shared Cells

A shared cell is a `struct` a copy of which is the same object. Its type is
`Shared<T>`, which the prelude declares with one field, `value`.
`Shared::new(value)` and `Shared { value }` each put a value into a new cell, a
copy of it where it is a place, so no cell aliases a variable or a field.

A copy of a cell is the same cell, so the deep copy of a value stops at one.
`Shared::new(c.value)` makes a separate cell. `T` is not affine: an affine value
has one owner, which drops it, and a cell every copy shares has none.

`c.value` is written whatever path reached `c`, a `&` included, and `c` needs no
`mut`: a cell starts
[the path a write goes through](./spec-expressions.md#variable-mutability)
again. In all else `value` is a field like any other: `&mut c.value` lends it,
and `for let x of &mut c.value` walks it.

<!-- {"fixture": "shared_cell.wado"} -->

```wado
test "a copy of a cell is the same cell" {
    let a = Shared::new(1);
    let b = a;
    b.value = 5;
    assert a.value == 5;

    let counter = Counter { hits: a };
    let copy = counter;
    copy.hits.value = 9;
    assert counter.hits.value == 9;
    assert a.value == 9;

    let separate = Shared::new(a.value);
    separate.value = 0;
    assert a.value == 9;
}
```

A cell is `Default` where `T` is, and `${c:?}` writes what it holds, as
`Shared(…)`.

Two cells have no `==` and no order, which could compare the cells or what they
hold. The program says which: `a.value == b.value` compares what they hold, and
`ref_eq(&a, &b)` asks whether they are one cell. One cell is always `ref_eq`. Two
cells may be, since the implementation may store equal content once: whether it
does is [unspecified](./spec-overview.md#behavior-classes). `ref_eq` takes cells
and nothing else, since only a cell has an identity.

<!-- {"fixture": "shared_cell.wado"} -->

```wado
let a = Shared::new(1);
let b = a;
let c = Shared::new(1);
assert a.value == c.value;
assert ref_eq(&a, &b);          // always
ref_eq(&a, &c);                 // false or true: the two may be stored once
```

A cell has no `Hash`, `Serialize` or `Deserialize` either: two holders of one
cell would become two. None of these five traits is derived for a type holding a
cell. A type that wants one writes it. A write to a cell changes what an `Ord`
or a `Hash` written over its value answers, so a key holding a cell is not
written while a map or a set holds it: a lookup would then miss an entry the
collection still has.

A cell does not cross a component boundary, for the reason it is not
serialized.

Rationale:
[WEP: Second-Class References](./wep-2026-12-22-second-class-references.md#sharedt).

## Parameters

### Method Receiver: `self` by Value

A method receiver is `&self`, `&mut self` or `self`:

<!-- {"fixture":"spec_memory_values.wado"} -->

```wado
impl Point {
    fn sum(&self) -> i32 { return self.x + self.y; }  // lent the receiver
    fn reset(&mut self) { self.x = 0; self.y = 0; }   // lent it to be written
}

test {
    let mut p = Point { x: 1, y: 2 };
    assert p.sum() == 3;
    p.reset();
    assert p.sum() == 0;
}
```

A by-value `self` is passed as any parameter is: copied, or [moved](./spec-affine.md#moves) when it is affine. `Option<i32>::unwrap` leaves its binding usable, and so does an iterator adapter: `it.take(2)` takes a copy of `it` and leaves `it` where it was.
Every value of `Point` is copyable, so a by-value `self` on it copies the receiver at every call. The declaration warns ([`self_by_value`](./spec-diagnostics.md#the-self_by_value-lint)):

<!-- {"fixture":"spec_memory_self_by_value.wado"} -->

```wado
impl Point {
    fn consume(self) -> i32 { return self.x; }
}

export fn run() {
    let p = Point { x: 1, y: 2 };
    assert p.consume() == 1;
    assert p.y == 2;
}
```

Called on a name that was lent a copyable value, by `&` or by `&mut`, a by-value `self` takes a copy as any plain use does:

<!-- {"fixture":"self_by_value_through_reference_copies.wado"} -->

```wado
fn head(r: &Option<i32>) -> i32 {
    return r.unwrap();
}

test "the receiver is copied out of what was lent" {
    let o = Option::Some(1);
    assert head(&o) == 1;
    assert o matches { Some(1) };
}
```

An affine value has no copy to take: the call would [move it out](./spec-affine.md#no-move-out-of-what-is-lent).

Every impl of a trait's method takes the receiver the trait declares.

### `mut` Parameters

A parameter declared `mut` may be written in the body, as a `let mut` binding
may ([Variable Mutability](./spec-expressions.md#variable-mutability)):

<!-- {"fixture":"spec_memory_values.wado"} -->

```wado
fn increment(mut n: i32) -> i32 {
    n += 1;   // mutates the local copy
    return n;
}

fn normalize(mut s: String) -> String {
    s = s.to_ascii_uppercase();  // rebinds local binding
    return s;
}

test {
    assert increment(1) == 2 && normalize("ab") == "AB";
}
```

Writing a `mut` parameter changes only the callee's copy ([Value Semantics](#value-semantics)). A `&mut T` parameter names the place it is lent, so a write to it reaches that place.

<!-- {"fixture":"spec_memory_values.wado"} -->

```wado
fn countdown(mut n: i32) with Stdout {
    while n > 0 {
        println(`${n}`);
        n -= 1;         // only modifies the local copy
    }
}

test {
    let x = 3;
    countdown(x);
    assert x == 3;      // every parameter is passed by value
}
```

Closures also support `mut` parameters:

<!-- {"fixture":"spec_memory_values.wado"} -->

```wado
let add_one = |mut n: i32| {
    n += 1;
    return n;
};
assert add_one(1) == 2;
```

Without `mut`, any assignment to a parameter is a compile error:

<!-- {"fixture":"spec_memory_assign_immutable_param.wado"} -->

```wado
fn bad(n: i32) {
    n = 10;
}
```

## Linear Memory

Beside the GC heap, a program has linear memory: bytes it reaches by address.
The `builtin` functions below read and write it, and are as raw as the Wasm
instructions they lower to. An address outside the memory traps. Nothing
else is checked, so which bytes an address names is the caller's to keep right.

### `AnyBits`

`AnyBits` is a sealed marker trait in the prelude. It holds for a type of which
every bit pattern of its width is a value, so a load from any bytes reads one.
The compiler states it, and a user `impl AnyBits` is a compile error.

- It holds for `i8` to `i64`, `u8` to `u64`, `f16`, `bf16`, `f32`, `f64` and
  `v128`.
- It holds for a newtype over a type it holds for, the `core:simd` lane types
  among them.
- It holds for a `flags` type, whose bits are a `u32` that `as` converts either
  way.
- It holds for nothing else. `bool`, `char` and an `enum` leave patterns out. A
  struct, a variant, a tuple or a reference may hold a GC reference. `i128` and
  `u128` are GC objects, and `()` has no width.

### Loads and Stores

| Built-in                                             | Does                                       |
| ---------------------------------------------------- | ------------------------------------------ |
| `builtin::load<T: AnyBits>(addr: i32) -> T`          | reads a `T` at `addr`                      |
| `builtin::store<T: AnyBits>(addr: i32, value: T)`    | writes `value` at `addr`                   |
| `builtin::size_of<T: AnyBits>() -> i32`              | the bytes a `T` takes, as a constant       |
| `builtin::memory_copy(dst: i32, src: i32, len: i32)` | copies `len` bytes; the ranges may overlap |

A load or a store moves exactly `size_of::<T>()` bytes, little-endian, at an
address of any alignment. A load of a signed integer narrower than 32 bits
sign-extends it, and of an unsigned one zero-extends it. A newtype moves as its
base does:

<!-- {"fixture":"spec_memory_any_bits.wado"} -->

```wado
let p = builtin::realloc(0, 0, 16, 32);
builtin::store(p, -1 as i16);
assert builtin::load::<u16>(p) == 0xFFFF;
assert builtin::load::<u8>(p + 1) == 0xFF;

builtin::store(p + 4, 21.5 as Celsius);
builtin::memory_copy(p + 8, p + 4, builtin::size_of::<Celsius>());
assert builtin::load::<Celsius>(p + 8) == 21.5 as Celsius;
assert builtin::load::<u32>(p + 8) == 0x41AC0000;
```

A type argument that is not `AnyBits` is a compile error:

<!-- {"fixture":"builtin_any_bits_refused.wado"} -->

```wado
let b = builtin::load::<bool>(p);
let c = builtin::load::<char>(p);
```

### Allocation

`builtin::realloc(old: i32, old_size: i32, align: i32, new_size: i32) -> i32`
is the component's `realloc`, which the canonical ABI calls to place in linear
memory a value it lowers. The canonical ABI fixes its type, and traps where the
address it returns breaks either of these, in `reallocate` of
`vendor/component-model/design/mvp/CanonicalABI.md`:

```python
trap_if(ptr != align_to(ptr, alignment))
trap_if(ptr + new_byte_length > len(self.opts.memory))
```

A Wado program calls it under the same rules:

- `align` is a power of two no greater than 16, the widest a Wasm value needs.
- With `new_size` above 0, it returns a block of `new_size` bytes, aligned to
  `align`, inside linear memory, that overlaps no block it handed out and was
  not given back.
- With `old` not 0, the block at `old`, of `old_size` bytes, is given back. A
  block it returns in its place holds the bytes the two sizes share, as the
  canonical ABI expects when it grows a string it transcodes.
- With `new_size` 0, it returns 0.
- A program must not give back a block twice, or give back an address it was
  not handed. What a call that does so does is unspecified: it may trap, or
  leave the allocator broken.

The address it returns is unspecified, and so is what a block holds where the
rules above say nothing: past what it kept, or once it is given back. The world
selects the allocator (see [`#[allocator]`](./spec-attributes.md)), and two
allocators may answer the same calls differently.

### Memory64

A program also has a second linear memory, of 64-bit addresses, which the
canonical ABI never reads. It holds what outgrows the first one's 4 GiB, and
its built-ins take `i64` addresses:

| Built-in                                                    | Does                                     |
| ----------------------------------------------------------- | ---------------------------------------- |
| `builtin::memory64_load<T: AnyBits>(addr: i64) -> T`        | reads a `T` at `addr`                    |
| `builtin::memory64_store<T: AnyBits>(addr: i64, value: T)`  | writes `value` at `addr`                 |
| `builtin::memory64_size() -> i64`                           | its size, in 64 KiB pages                |
| `builtin::memory64_grow(delta: i64) -> i64`                 | grows it by `delta` pages; the old size  |
| `builtin::memory64_fill(dst: i64, value: u8, len: i64)`     | sets `len` bytes to `value`              |
| `builtin::memory64_copy(dst: i64, src: i64, len: i64)`      | copies within it; the ranges may overlap |
| `builtin::copy_to_memory64(dst: i64, src: i32, len: i32)`   | copies `len` bytes from the first memory |
| `builtin::copy_from_memory64(dst: i32, src: i64, len: i32)` | copies `len` bytes to the first memory   |

It starts empty. The two memories are apart: an address names different bytes
in each.
