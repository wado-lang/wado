# Affine Types

An affine type is move-only: a value of it is used by value at most once. An
affine resource is one, and so is a type that implements [`Drop`](#drop). A
[`&mut T`](./spec-memory.md#writable-references) is one too. So is every type
that holds one of these at any depth. The rest of this chapter follows from
four rules:

- A position that takes a value moves it, and `move` is written where a place
  held it. Every other position reads the value where it stands.
- A value has one owner. A reference owns nothing, so no value moves out
  through one.
- A value that has not moved drops exactly once, when its owner stops holding
  it.
- Code that may copy a value is not handed an affine one.

Rationale: [WEP: Affine Types](./wep-2026-10-17-affine-types.md).

## Declarations

A named `struct` or `variant` that holds an affine value in a field or a case
is declared `affine`. One that holds none may not be, unless it implements
`Drop`. Either mismatch is an error naming the declaration
(`AFFINE_DECLARATION`). A field typed by a type parameter holds nothing for
this rule, since the parameter is copyable unless an instantiation says
otherwise. A tuple, an anonymous struct and a newtype have no declaration to
mark, so each is affine when something it holds is.

<!-- {"fixture":"affine_declarations.wado"} -->

```wado
affine struct Holder {
    c: Counter,
    n: i32,
}

affine variant Slot {
    Empty,
    Held(Holder),
}

affine struct Bag {
    items: List<Counter>,
}

type Wrapped = Holder;

test {
    let slot: Slot = Empty;
    assert slot matches { _::Empty };
    let bag = Bag { items: [] };
    assert bag.items.is_empty();
}
```

## Moves

The positions that take a value are a binding, a by-value parameter, a
`return`, an element of an aggregate, a by-value `self`, a converting `as` cast, a
by-value pattern, and the handler of a `with`. An affine value reaches one only
where [`move`](#the-move-operator) gives it away or no place holds it: a place
written there without `move` is a compile error (`TYPE_MISMATCH`).

<!-- {"fixture":"move_unwritten_error.wado"} -->

```wado
fn misuse(conn: Conn) {
    take(conn);         // ERROR: write `move conn` to give it away, or `&conn` to lend it
}
```

Using a place after a move out of it is an error too.

<!-- {"fixture":"spec_components_use_after_move.wado"} -->

```wado
pub resource Counter {
    fn bump(&self);
    fn consume(self);
}

fn eat(c: Counter) { }

fn misuse(c: Counter, d: Counter) {
    eat(move c);
    c.bump();              // ERROR: affine value `c` used after it was moved
    (move d).consume();    // a by-value `self` takes `d` too
}
```

The check follows control flow, and tracks each place: a binding, or a field
path under it. Moving `h.f` out of an owned `h` leaves its other fields usable.
Storing into a place makes it usable again.

A closure body is [lent](./spec-functions.md#capture) the affine values it
captures, and a guard what its pattern binds, so neither moves one. A guard may move another local, which is then gone in
the arms after it too, since they run where the guard fails. A global is never
read by value, since no check follows it across functions.

The scrutinee of a `match`, an `if let` or a `let ... else` is taken by value, so
an affine place there is written `move opt`, or lent as `&opt`. A `move opt` is
given away whichever arm runs and whether the pattern matches or not. A
`matches` lends its operand unless `move` gives it away.

### The `move` Operator

`move x` gives the value of `x` away. It applies to a value of any type, so a
copyable value given away is gone too: using `x` afterwards is an error until
`x` is assigned again. A reference that reached a copyable `x` before the move
still reads the value it had.

<!-- {"fixture":"move_prefix.wado"} -->

```wado
let names: List<String> = ["a", "b"];
let ctx = Ctx { names: move names, depth: 0 };
assert ctx.names.len() == 2;
```

The result is a value no place holds. It may be taken, or lent as any such value
is, and then it drops as the statement ends:

<!-- {"fixture":"move_prefix.wado"} -->

```wado
let d = keep(Conn { id: 3 });
assert (move d).peek() == 3;
assert dropped() == "3;";
```

The operand is a variable the body owns, or a field path under one. It is an
error to `move` anything else: a value a call returns, which is given away as it
is, or what the body does not own, which is a value behind a reference, an
element, a `global`, or a closure's capture.

<!-- {"fixture":"move_out_of_what_is_not_owned_error.wado"} -->

```wado
fn lent(n: &Named) -> i32 {
    return count(move n.name);
}
```

A postfix operator binds tighter than `move`, so `move a.close()` moves the
result of the call and is an error. Write `(move a).close()`.

### No Move Out of a Reference

Reading an affine value by value through a `&` or `&mut`, `&self` included, is
a compile error. Indexing reads an element through a reference, so `list[i]`
is such a read too.

<!-- {"fixture":"spec_components_move_out_of_reference.wado"} -->

```wado
affine struct Holder { f: Fields }

impl Holder {
    fn peek(&self) -> Fields {
        return self.f;       // ERROR: cannot move affine type `Fields` out of a reference
    }
}
```

<!-- {"fixture":"spec_components_consume_holder.wado"} -->

```wado
impl Holder {
    fn into_fields(self) -> Fields {
        return move self.f;  // OK: the method owns the holder
    }
}

test {
    let holder = Holder { f: Fields::new() };
    assert (move holder).into_fields().copy_all().is_empty();
}
```

<!-- {"fixture":"spec_components_copy_out_of_reference.wado"} -->

```wado
fn first(list: List<Fields>) -> Fields {
    return list[0];      // ERROR: cannot move affine type `Fields` out of a reference
}
```

A value a call returns belongs to the caller, even when the call took it out of
what a reference reaches.

<!-- {"fixture":"spec_components_extract_through_mut.wado"} -->

```wado
fn take_last(list: &mut List<Fields>) -> Option<Fields> {
    return list.pop();   // OK: `pop` takes the element out
}

test {
    let mut list: List<Fields> = [];
    take_last(&mut list);    // the result nothing binds is dropped
    assert list.is_empty();
}
```

## Generic Code

A type parameter written `affine T` admits an affine type argument, and its
body is checked with `T` affine. An associated type written `affine type Item;`
is affine the same way.

<!-- {"fixture":"affine_param_moves_once.wado"} -->

```wado
fn wrap<affine T>(x: T) -> Option<T> {
    return Option::Some(move x);
}

test {
    let f = wrap(Fields::new()).unwrap();
    assert f.copy_all().is_empty();
}
```

A type parameter or an associated type without the mark may be copied. An
affine argument for one, or an `impl` binding an affine type to one, is an error
naming it (`AFFINE_ARGUMENT`). A trait's parameter is one too: `impl Tr<Conn>`
and a bound `S: Tr<Conn>` are errors under `trait Tr<T>`.

<!-- {"fixture":"affine_argument_for_unmarked_param.wado"} -->

```wado
fn dup<T>(x: T) -> [T, T] {
    return [x, x];
}

export fn run() {
    let pair = dup(Fields { n: 1 });
}
```

A bound pinning an associated type to an unmarked parameter narrows it to types
that are not affine, whatever its declaration admits. `Index` declares
`affine type Output`, so a body may not copy a `C::Output` out of `C: Index<i32>`,
and it may copy the `A` of `C: Index<i32, Output = A>`:

<!-- {"fixture":"affine_assoc_type_narrowed_by_pin.wado"} -->

```wado
fn first<A, C: Index<i32, Output = A>>(c: &C) -> A {
    return c[0];
}

test {
    let xs: List<i32> = [7, 8];
    assert first(&xs) == 7;
}
```

A `&mut U` a function or method call hands to an unmarked type parameter lends
a `&U` instead, where `&U` meets every bound the parameter declares: the body
may copy what it is given, and a `&U` permits all it may do with a `&mut U`.
So `buf.push_str(other)` takes an `other: &mut String`. A parameter only the
`&mut` meets, such as `I: Iterator` over `&mut I`, still needs the mark.

<!-- {"fixture":"mut_ref_lent_shared_to_unmarked_param.wado"} -->

```wado
test "a &mut String passes where an AsStrSlice is expected" {
    let mut s: String = "ab";
    let other: &mut String = &mut s;
    let mut buf: String = "<";
    buf.push_str(other);
    other.push('c');
    assert buf == "<ab" && s == "abc";
}
```

The mark belongs to the parameter's declaration, not its name: a method's `T`
that shadows its impl's `affine T` is unmarked unless written so. An `impl`
method restates every `affine` its trait's method declares, since a call
through the trait may hand it an affine argument.

An `impl` whose type parameter is unmarked does not apply to an affine
argument, so its methods are not found on that instance. A trait's mark does
not reach the parameter an `impl` binds to it: under `trait Sink<affine U>`,
`impl<U> Sink<U>` may copy its `U`, and a call handing it an affine one is the
error.

<!-- {"fixture":"affine_argument_misses_unmarked_impl.wado"} -->

```wado
struct Cell<affine T> {
    value: T,
}

impl<T> Cell<T> {
    fn twice(&self) -> [T, T] {
        return [self.value, self.value];
    }
}

export fn run() {
    let cell = Cell { value: Fields { n: 1 } };
    let pair = cell.twice();
}
```

An affine type implements only an `affine trait`, whose default bodies and
signatures treat `Self` as affine. Implementing a trait without the mark for an
affine type is an error at the impl (`AFFINE_DECLARATION`).

<!-- {"fixture":"affine_impl_of_affine_trait.wado"} -->

```wado
affine trait Named {
    fn name(&self) -> String;

    fn shout(&self) -> String {
        return `${self.name()}!`;
    }
}

impl Named for Holder {
    fn name(&self) -> String {
        return "holder";
    }
}

test {
    let h = Holder { f: Fields::new() };
    assert h.shout() == "holder!";
}
```

## Drop

The owners of a value are a parameter, a local, a temporary and an aggregate.
An owner stops holding a value at the first of these:

- Its scope ends, on any path out of it. A function's parameters are the
  outermost locals of its body.
- It is a temporary or a value its statement discards (`make();`,
  `let _ = make();`), and its statement ends. A `with` owns a handler it is
  given by value the same way. A temporary a `let` keeps borrowed is the
  exception, below.
- It is a temporary in a loop's head, and its iteration ends: after the body,
  and in a C-style `for` after the update too. The head runs once per
  iteration: a `while` condition or let chain, or a C-style `for` condition. A
  `for` update is a statement of its own. A for-of evaluates its iterable once,
  as part of the for-of statement.
- An assignment replaces it: `x = value` drops what `x` held, and a store into a
  field or an element drops what the slot held.
- It is the part of a by-value pattern that no binding takes. It drops as the
  arm is entered, after the guard, or as the `let` binds.
- What holds it drops.

The owners that stop together drop in the reverse of the order they began
holding. A trap does not unwind, so it runs no drops.

A temporary a `let` keeps borrowed stops holding its value when the `let`'s
scope ends, as a local declared there would, after the `let`'s own bindings.
The `let` keeps the borrow written as its initializer, or as an operand of a
struct, tuple or list literal or of a cast that it keeps, and the temporary
borrowed is the operand of that `&` or `&mut`, or what a field read (a tuple's
constant index among them) or a dereference of the operand reads from. This is
Rust's temporary lifetime extension. A temporary only a call's operand borrows
is not kept, whatever the call returns.

<!-- {"fixture":"affine_temporary_extended_by_let.wado"} -->

```wado
test {
    blk: {
        let a = &make(1);
        let b = &mut make(2);
        b.n += 10;
        let [c, d] = [&make(3), &make(4)];
        let p = Pair { a: &make(5), b: &make(6) };
        let n = &make(7).n;
        let xs: List<&Tok> = [&make(8)];
        assert DROPPED.is_empty();
        assert [a.n, b.n, c.n, d.n, p.a.n, p.b.n, *n, xs[0].n] == [1, 12, 3, 4, 5, 6, 7, 8];
    }
    assert DROPPED == [8, 7, 6, 5, 4, 3, 12, 1] as List<i32>;
}
```

<!-- {"fixture":"affine_pattern_drops_unbound_parts_on_arm_entry.wado"} -->

```wado
test "a struct pattern drops the fields it leaves out" {
    let d = DROPS;
    let p = P { a: Tok { id: 1 }, b: Tok { id: 2 } };
    match move p {
        P { a, .. } => {
            assert DROPS - d == 1;
            assert eat(move a) == 1;
            assert DROPS - d == 2;
        },
    }
    assert DROPS - d == 2;
}
```

What a drop does is the type's `Drop`, a prelude trait:

```text
pub affine trait Drop with () {
    fn drop(self);
}
```

- A type with an impl runs its `drop`. The body may move fields out of `self`,
  and the fields left at its end are dropped. A pattern may take `self` apart,
  but nothing may hold it whole, since wherever it went it would run `drop`
  again.
- A type without an impl drops its fields in declaration order.
- Only an affine type implements `Drop`, since a copyable type would run it for
  every copy. A type that implements it is never partially moved, outside its
  own `drop`: no field read, pattern or
  [`..base`](./spec-literals.md#base-spread) takes an affine part of it.
- `builtin::drop(value)` drops any value where it is called.

A drop's effects are ambient: a function declares no effect for a drop it
performs, written or implicit. `Drop::drop` is declared
[`#[ambient(_)]`](./spec-effects.md#ambient-functions), so an impl's body
performs what its release needs without declaring it.

## References into Affine Values

A value refers into a local when it is a reference to the local or to a place
inside it, a closure lent it, or a value built from one whose type may hold
a reference: a struct or tuple holding one, or what a call returns when it was
handed one. A call may store what any of its operands refers into through each
`&mut` it takes. A `let mut` tuple refers, in every element, into what any
element does, since a store may land in any of them.

A borrow `&x` or `&mut x` handed to a parameter declared `&P` or `&mut P` stays
out of the result where the declared return type holds no reference that could
point into a `P`: none to `P` itself, to a type a `P` holds, or to a type
parameter. It is likewise never stored through another parameter declared
`&mut Q` where `Q` holds no such reference. Such a result, or such a `Q`, still
carries what `x` refers into. A parameter declared a type parameter, or a callee
that is a closure or a `fn` value, hands the borrow on.

<!-- {"fixture":"affine_reference_call_result_unrelated.wado"} -->

```wado
test {
    let mut t = Tok { id: 1 };
    let n = Name { text: "a" };
    let id = read(&mut t);
    let v = view(&t, &n);
    let w = t.label(&n);
    let x = Tok::label(&t, &n);
    let moved = move t;
    assert id == 1;
    assert v.name.text == "a";
    assert w.name.text == "a";
    assert x.name.text == "a";
    assert moved.id == 1;
}
```

A value referring into an affine local is read only while the local holds what
it read, where dropping the local acts on something: a resource, a type that
implements `Drop`, or a value of an `affine` type parameter, at any depth. A
local affine only for the `&mut`s it holds drops nothing, so a read through it
after it moved reads what it held. The compiler refuses (`TYPE_MISMATCH`):

- a read of it after the local moved, or after the local's scope ended;
- a read of it after an assignment to a place holding what it reads, which
  drops the old value. A read of the assigned place itself is still allowed,
  since the assignment writes in place, unless that place had moved;
- a read of it after a `&mut` use, other than through it, of a place of the
  local that holds what it reads or lies inside that, such as a method taking
  `&mut self`, which may have moved out a part of the local. A use through a
  reference or a closure counts for the whole local it reaches. A store into an
  element, `c[i] = v`, is a use of `c` where dropping the element acts on
  something, whichever element the reference names;
- a `return` of it from the body declaring the local;
- a `&mut` parameter, or a variable a closure is lent, left holding it when the
  body ends;
- a store of it into a global.

<!-- {"fixture":"affine_reference_used_after_move.wado"} -->

```wado
test {
    let t = Tok { id: 7 };
    let r = &t;
    builtin::drop(move t);
    assert r.id == 7;
}
```

A borrow of an affine temporary refers into it as into a local whose scope is
the temporary's statement, its iteration where a loop's head holds it, or the
`let`'s scope where a `let` keeps the borrow, and the same rules hold. A
temporary is any value no place holds: a call's result, a literal, what `?`
unwraps, a converting cast. A converting cast makes a value of its own, so it
takes its operand. A cast between types that share a base names its operand's
place (`spec-types.md` § Casts), so it is a temporary where its operand is one.

> Not yet implemented: a cast between types that share a base makes a value of
> its own too, and takes its operand.

<!-- {"fixture":"affine_temporary_reference_read_after_statement.wado"} -->

```wado
test {
    let r = &id(&make(1));
    assert r.n == 1;
}
```

<!-- {"fixture":"affine_temporary_reference_through_try_and_cast.wado"} -->

```wado
fn tried() -> Result<i32, String> {
    let r = &id(&(make(1)? as Alias));
    return Ok(r.n);
}

test {
    assert tried().unwrap() == 1;
}
```
