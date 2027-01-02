# WEP: Second-Class References — `&` Lends, and Is Not a Type

> I wanted & to be a "second-class" parameter-passing mode, not a first-class
> type, and I still think this is the sweet spot for the feature.
>
> — Graydon Hoare, the creator of Rust, quoted in
> [Second-Class References](https://borretti.me/article/second-class-references/)

## Context

Wado took Rust's spelling and made `&x` a value that names a place. Wasm GC has
no such value. A GC reference names an object, never a variable, a field or an
array element. The rest of the model works around that:

- A `&T` shares a `struct` and copies an `i32` or a `variant`, so a generic body
  answers by the kind of its type argument.
- A `&mut T` needs write-back, scopes, affinity, reborrowing and `RefMut`.
- A reference can be stored and returned, so eliding a copy needs an analysis of
  what every function retains and what every reference points to.
- `&&T`, `List<&T>`, a newtype over a reference and a type parameter bound to
  one each need rules of their own.

Every rule meets every other, and the bugs are in the meetings.

Value semantics, and eliding copies by static analysis, work and stay.

### What Wado has that Rust does not

In Rust a `&` does three jobs. It avoids a copy, it keeps a pointer from
dangling, and it says where a write goes. The first two force it to be a type
with a lifetime.

Wado's collector already prevents dangling, and its values are already shared
where nobody can tell. What is left is to say where a write goes, and to be
certain that no copy is made. Neither needs a type.

Borretti lists what second-class references cost a language. Most of it is the
cost of losing the first two jobs:

| The cost he names                        | In Wado                                                              |
| ---------------------------------------- | -------------------------------------------------------------------- |
| An iterator cannot store a reference     | It stores the collection, as a value                                 |
| A function cannot return a reference     | It returns a value, or [projects](#a-projection-lends-a-part) a part |
| Trees and graphs become pools of indices | A tree is a value, and a graph holds [`Shared<T>`](#sharedt)         |
| An interned string needs its pool        | A `StrSlice` keeps the storage it views alive                        |
| What a closure may capture is unclear    | [What it reads is copied, what it writes is lent](#closures)         |

## Decision

The spelling alone says what happens to a variable, whatever its type:

| Written              | Means                           |
| -------------------- | ------------------------------- |
| `f(x)`               | `f` receives a copy             |
| `f(&x)`, `f(&mut x)` | `f` is lent `x`                 |
| `f(move x)`          | `f` receives `x`, which is gone |

Beside these there is one type, `Shared<T>`, for a mutable object with several
holders.

The rules are kept few, and a rule has no exception for convenience. In
particular, a literal is written as a variable is: a parameter that lends takes
`&` whatever the argument.

```wado
f(&x);
f(&[1, 2, 3]);
xs.sort_by(&by_name);
xs.sort_by(&|a, b| a.cmp(&b));
```

### `&` and `&mut` are syntax

A lend gives access to a place until a point the syntax fixes. It is written in
these positions and no others:

| Position                      | Example                                   | The lend ends                      |
| ----------------------------- | ----------------------------------------- | ---------------------------------- |
| A parameter, and its argument | `fn f(p: &T, q: &mut U)`, `f(&x, &mut y)` | when the call returns              |
| A receiver                    | `&self`, `&mut self`                      | when the call returns              |
| The scrutinee of an arm       | `if let Some(p) = &mut x { … }`           | at the end of the arm              |
| The iterable of a loop        | `for let v of &mut xs { … }`              | with the loop, and `v`'s each turn |
| The handler of a `with`       | `with Counter => &mut c do { … }`         | at the end of the block            |
| A projection's result         | `fn last(&mut self) -> &mut T`            | with the use of it                 |

A `fn` type states the same modes: `fn(&T, &mut U) -> V`.

Everything else is an error, and the diagnostic names what to write instead:
`let r = &x`, a field of `&T`, `List<&T>`, `Option<&T>`, `&&T`, a type argument
of `&T`. So is a `&` scrutinee of a destructuring `let` or a `let … else`, which
has no arm to end. What was lent cannot be kept.

A lent name is the place itself, and has the place's type. There is no
dereference, so `*` is no longer a unary operator:

```wado
fn bump(n: &mut i32) {
    n += 1;          // not `*n += 1`
}
```

The name is used as the variable it stands for would be, with less allowed:

- Used plainly, it is copied.
- It is lent on by `&`, and by `&mut` only if it was lent by `&mut`.
- What was lent by `&` is not written. That ends at a [cell](#sharedt), whose
  `value` is writable whatever reached the cell.
- It is not moved, since it is not the borrower's.

A value no variable holds may be lent, a literal or a call's result. A write to
it is gone with it.

One rule holds for every type: a `&mut` is the place for as long as the lend
lasts. An implementation passes a `struct`'s object, and passes an `i32` in and
returns it beside the result. Only
[a write by another route](#a-place-written-while-it-is-lent) could tell the two
apart.

### A lend never copies

This is a promise, not an optimization. A lend copies nothing of what it lends,
whatever the type and at every optimization level. `&T` and `T` therefore say
different things for a copyable type too. A `p: &T` looks at the caller's value,
and a `p: T` receives a value of its own.

A scrutinee follows the same rule. Written plainly, what the pattern binds is a
copy. Written with `&` or `&mut`, it is lent. A pattern that binds nothing copies
nothing, so `opt matches { Some(_) }` works on an affine value. What a loop does
follows from [the methods it calls](#iterators-and-slices-are-values).

### `move` hands a value over

`move x` gives the value away without a copy. A later use of `x` is an error
until `x` is assigned again:

```wado
let ctx = Ctx { names: move names, depth: 0 };
```

Every move out of a variable is written, whatever the type. An affine value has
no copy, so `f(conn)` is an error, and the diagnostic names `f(move conn)` and
`f(&conn)`. The rule is the same everywhere a value is taken:

```wado
let b = move a;
return move conn;
match move opt { … }
for let c of move conns { … }
(move conn).close();
```

A value no variable holds takes no `move`: `open()?.close()`. A `match move opt`
gives `opt` away whichever arm runs, and so does an `if let` that does not match.

A receiver leaves out the `&` or `&mut` of a lend, and nothing else. An operator
stands for a method call, so its operands are taken as the method declares them.
`a == b` calls `eq(&self, other: &Self)`, which is lent both, so it works on an
affine value.

A variable the body owns is moved, and so is a field path under one:
`move h.conn`. Nothing is moved out of a lent name, an element, a `global`, a
cell or a closure's capture. Two elements of an affine type are exchanged by
`xs.index_swap(i, j)`, and an `Option` is emptied by `take()`.

A generic body whose parameter is declared `affine T` writes `move` as any code
handling an affine value does.

### Other copies are elided where possible

`f(x)`, `Ctx { names }` and `return self.items` copy in meaning. The compiler
elides what it can, and the specification promises nothing about it, a value at
the last use of its variable included. Wado is a language of values, and only a
mark says that one is not copied.

Code that must be certain lends the value, moves it or shares it. The compiler
reports the copies it left as remarks. No attribute turns a remaining copy into
an error, since the optimizer would then decide which programs compile.

### A projection lends a part

A function whose result is a lend ends in `yield` instead of `return`:

```wado
impl<T> Stack<T> {
    fn last(&self) -> &T {
        yield &self.items[self.items.len() - 1];
    }

    fn last_mut(&mut self) -> &mut T {
        yield &mut self.items[self.items.len() - 1];
    }
}

stack.last_mut().count += 1;
```

The result is a place, used as any other is:

```wado
let top = stack.last();         // a copy
show(&stack.last());            // lent
bump(&mut stack.last_mut().n);  // lent, and written
```

The projection is lent its receiver and arguments until that use ends. It then
resumes after its `yield` and finishes. A write is back in place by then,
whatever the type. Each path yields once or diverges. Every exit from the use
finishes the projection: its end, a `return`, a `break`, a `continue` and a `?`.
A trap does not.

A projection may yield a value it computed, as `&` of any value no variable
holds. A slice `xs[a..<b]` is one.

A projection is called by name. It is not a value, so no `fn` type returns a
lend. Nor does a lend sit inside a result, so an `Option<&T>` is not returned.

Projections lent to one call finish in the reverse of the order they started in,
as values drop.

### Indexing

`c[i]` is a projection, through one of two traits. The use decides which:

- A read or a `&` goes through the reading projection. It replaces `IndexRef`
  and `IndexValue`.
- A write into the element, or a `&mut`, goes through the writing projection. It
  replaces `IndexRefMut`, and takes every element type. `map[k].push(x)` looks
  `k` up once.

`c[i] = v` stays `IndexAssign`, since `map[k] = v` inserts a key the map does not
hold, and there is no place to lend before it does.

### Iterators and slices are values

> Superseded in part by [WEP: Walks](./wep-2026-12-31-walks.md): no value iterates,
> and a `for` calls a walk. What this section says of slices stands.

An iterator holds the collection it walks, and yields values:

```wado
struct ListIter<T> { xs: List<T>, at: i32 }
```

A `Slice<T>` and a `StrSlice` hold no reference in their type, so they are
stored and returned as any value is. They share the storage of the collection or
the string they came from. What a slice reads after a write to that source is
unspecified, though never outside the storage. The compiler warns of such a read
where it sees one. An iterator over a sequence shares its storage in the same
way.

A slice that no write shows through would be better, and the rule leaves room
for it: a program that keeps to the rule means the same under both. It takes a
copy somewhere. Made where the slice is made, an analysis has to remove it, and
where that fails a lexer copies its whole input once a token. Made at the write,
each write to an element first checks whether a slice is out, which cost a tight
loop 20% to 69%.

A `for` is a way to write method calls, so its iterable stands where their
receiver does, and means what a receiver means:

- `for let v of it` over an iterator calls `it.next()` each turn. The receiver of
  `next` is `&mut self`, so the loop advances `it` where it is.
- `for let v of xs` over a collection calls `xs.into_iter()` once. The iterator
  shares the storage of `xs`, so what the loop visits after its body writes to
  `xs` is unspecified. `for let v of move xs` consumes `xs`.
- `for let v of &xs` and `for let v of &mut xs` lend one element a turn of a
  sequence indexed by `i32`, through its projections, and copy nothing. The
  prelude trait `Indexed` names such a sequence. It is apart from `Sequence`,
  whose `at` hands out a copy, so that a list of affine elements is one.

`for let v of xs` binds a copy of each element, as `let v = xs[i]` does. Lending
the element instead would be cheaper, but an unmarked name would then mean a copy
in one place and a lend in another. The cost is the optimizer's to remove: where
the body neither writes nor keeps `v`, and does not write `xs`, the loop can
compile as `for let v of &xs` does.

No iterator adapter takes a lend, so an affine collection is walked by `for`, or
by a function that is lent a closure.

### Closures

A closure copies the variables it reads, and is lent the ones it writes. A
variable it both reads and writes is lent. A variable of an affine type has no
copy, so it is always lent.

Being lent a variable, a closure cannot be kept. It is called, lent, or bound
directly by a `let`, and it is an error to store it, return it or pass it by
value. The closure's body decides, never where it stands, so a closure means
the same bound to a variable or not:

```wado
xs.each(&mut |x| count += x);

let mut add = |x| count += x;
xs.each(&mut add);
count = 0;                       // `add` is not being called, so nothing is lent
xs.each(&mut add);
```

The `let` keeps no lend. It names which variables the closure is lent, and each
call of the closure, or lend of it, lends them for that long.

There is no `fn mut` type. A closure that writes a variable is bound by
`let mut` and lent by `&mut`, as any value that is written:

| Parameter       | The callee    | The closure may write a variable |
| --------------- | ------------- | -------------------------------- |
| `f: fn(T)`      | may keep it   | no                               |
| `f: &fn(T)`     | only calls it | no                               |
| `f: &mut fn(T)` | only calls it | yes                              |

State that travels with a closure lives in a `Shared<T>`. Writing what a cell
holds does not write the variable holding the cell, so the closure copies the
cell and may be kept:

```wado
let hits = Shared::new(0);
on_click(|| hits.value += 1);
on_reset(|| hits.value = 0);
```

Its type does not show the state, as the type of a closure writing a cell does
not today. The `Shared` where it is made does.

A closure reads a variable it copied as it was when the closure was made. A lint
warns where the variable is written after that and the closure is then called.

### `Shared<T>`

`Shared<T>` is for what a value cannot say: several holders of one mutable
object. A signal copied into two closures and a graph with a cycle need it.

It is an ordinary `struct` in the prelude but for one mark, which only the
standard library may write:

```wado
#[compiler_item("shared")]
pub struct Shared<T> {
    pub value: T,
}
```

The mark means that a copy is the same object. What follows from it:

- A deep copy stops there.
- A write to `value` needs no `mut`.
- No `Eq`, `Ord`, `Hash`, `Serialize` or `Deserialize` is derived, for a cell or
  for a `struct` holding one.
- A cell does not cross a component boundary.
- `T` is not affine, since no holder of a cell is the one to drop it.

Everything else is a plain field and plain `impl`s:

```wado
let hits = Shared::new(0);
let same = hits;
same.value += 1;       // hits.value is 1
bump(&mut hits.value); // lent as any place is
```

Two cells have no `==`, which could mean either of two things. The program says
which: `a.value == b.value` compares what they hold, and `ref_eq(&a, &b)` asks
whether they are one. `ref_eq` takes cells and nothing else, since only a cell
has an identity.

### `Borrow<R>`

`Borrow<R>` is what a WIT `borrow<R>` is where it stands inside a record, an
option or a list. No lend goes there, and the host asks for one:

```wado
let mut held: List<Borrow<Buffer>> = [];
for let b of &buffers {
    held.push(Borrow::of(b));
}
executable.execute(held);
```

It is an ordinary type of the prelude, whose `R` is an affine resource. It holds
the handle and owns nothing, so it is copied, stored and returned, and dropping
one drops no resource. A `borrow<R>` that is itself a parameter stays `&R`.

Nothing at compile time says that the resource is still there when the host is
given the `Borrow`. The host traps on a handle that names nothing. A handle's
number may be given to another resource after a drop, and the host cannot tell
that one apart. A build that
[checks contracts](./spec-assertions.md#contract-checks) traps there too.

### A place written while it is lent

A lend copies nothing, so a write to the place by another route would show
through it. This does not take threads. A callee can hold the cell its argument
came out of:

```wado
fn add(p: &Point, c: Shared<Point>) -> i32 {
    c.value.x += 100;
    return p.x;
}

add(&c.value, c);
```

#### A variable

A variable is reached by its name alone, so the source decides, and the rule is
complete. While a place is lent by `&mut`, nothing else uses it, a part of it or
what holds it. While it is lent by `&`, nothing writes one of them.

- A call's lends start once every argument is evaluated. So `xs.push(xs.len())`
  is accepted, and so is `f(&mut x, x)`, which hands over a copy taken before.
  `f(&mut x, &x)` and `f(&x, move x)` are errors. An assignment, compound or
  not, is lent its target once its value is evaluated.
- Two fields of one value are apart. Two elements are not, whatever their
  indexes, since a projection is lent the whole collection.
- Calling a closure, or lending it, uses the variables it is lent.

#### A cell or a `global`

A `Shared<T>` and a `global` can be reached from anywhere, so the whole program
is analysed. A write that certainly reaches what is lent is an error, and one
that may do so warns.

Lending a place by `&mut` counts as a write to it there and then, whether or not
the borrower writes. So `&mut` means the same here as on a variable, and whether
a program is refused, or traps, does not hang on what the borrower's body does.

What happens where only a warning stands is unspecified. A read through the lend
sees the value from before or after the write, a write through it may be lost or
may win, and a projection may trap as it finishes. A read by another route of
what is lent by `&mut` sees the value from before or after a write through the
lend. No value is ever malformed. A build that
[checks contracts](./spec-assertions.md#contract-checks) traps at the write
instead.

A suspension point counts as a call of every export that another task may be
running there. A variable lent across one is safe.

An error rests on certainty alone, so a better analysis turns a warning into an
error only for a program that was already wrong.

## Declined

- `&T` as sugar for `Box<T>`. If the box copies `x`, a write through `&mut x`
  never reaches `x`. If it shares with `x`, every alias of today comes back.
- `inout` in place of `&mut`. A `&` that compiles in both languages lends in
  both, and existing declarations keep their spelling.
- `class`. All it adds to `Shared<T>` is a shorter way to write the same thing.
- `Box<T>` as the name of the cell. A Rust `Box` has one owner, and cloning it
  makes another box. The nearest Rust type is `Rc<RefCell<T>>`.
- `&T` in fields only. It brings back retention, and with it the analysis this
  removes.
- A keyword on a closure that says how it captures. A plain use already copies.
- A check at run time in every build. It costs every write to a cell for a case
  the analysis mostly settles.

## What it costs

- A `struct` holding a `&` or a `&mut` is redesigned by hand. It owns the value,
  takes the lend at each call, or holds a cell.
- Turning a `&T` field into a `T` may add a copy where the source is read again.
- A function returning an `Option<&T>` returns an `Option<T>`. One returning an
  `Option<&mut T>` splits into a test and a projection.
- A stored closure that writes a variable moves the variable into a cell.
- A closure no longer sees a write made to a variable after the closure was made,
  and no error says so. The lint does.
- No adapter advances an iterator in place, as `(&mut it).take(2)` does today.
- Two elements of one list are not lent to one call by `&mut`.
- Code that shares state writes `.value`.
- Code that hands a resource on writes `move`.

## Roadmap

Each step writes its rules into the specification in the same change, since the
examples there quote fixtures that compile.

- [x] `move` is accepted, the corpus writes it, and then no variable moves
  without it.
- [x] Projections exist, and indexing goes through them.
- [x] `Shared<T>` is a `struct` with `value`.
- [x] A closure copies what it reads and is lent what it writes, and `fn mut` is
  gone.
- [x] A `for` over `&xs` lends through a projection, no iterator yields a `&mut`
  or is one, and the specification says what a slice shares.
- [x] Gale holds no stored or returned reference, and is no slower for it. It
  goes first because it spends the most time in copies.
- [x] The rest of the corpus holds none either, and no iterator yields a `&`. A
  walk over a map gives values. What holds the borrows of a host's binding, such
  as `core:linear`'s `ListView`, keeps them until a reference is no type, when
  [`Borrow<R>`](#borrowr) replaces a resource's.
- [x] A reference is no type: a `&` anywhere but in a lend is an error, and the
  unary `*`, `Ref`, `RefMut`, the `impl`s for `&T` and `&mut T`, `lost_write`,
  and what `stale_reference` said of a `&` are gone.
- [x] The analyses that existed for stored references are deleted, and so is
  what the compiler did for an `impl` for a reference, a newtype over one, a
  reference to a reference, reborrowing, and the affinity of `&mut`.
- [x] The specification says that `&`, `&mut` and `move` never copy, and the
  compiler holds to it at every optimization level.
- [x] A write that certainly reaches what is lent of a cell or a `global` is an
  error, one a called function makes included.
- [x] A write that may reach what is lent of a cell or a `global` warns, and so
  does one that is certain but that the error does not see.
- [ ] A build that checks contracts traps at a write to a cell or a `global`
  that is lent, where the compiler did not rule one out. An option for the
  compiler's developers checks every lend, so running the tests under it finds
  a write the analysis missed.

## Known gaps

- A closure lent to a projection is not judged past the projection's call. In
  `for let _ of &noting(&xs, &mut |x| n += x)`, the body may use `n`.
- `call(&f, move t)`, where `f` is a closure lent an affine `t`, is accepted,
  and so is `call(&|| t.id, move t)`.
- A closure assigned to a variable whose earlier closure was lent a place that
  has moved is refused when it is called, whatever the new one is lent.
- `lent_write` does not count what runs while a synchronous import does. A page
  runs its listeners in `button.click()`, and one may empty the list being
  walked around the call.
- `lent_write` takes a write to a cell the function made for one no caller sees.
  A task that hands the cell on, waits and then writes it is not counted against
  another task that is lent the same cell.
- A build that checks contracts does not trap at a `Borrow` whose handle number
  was given to another resource.
- A projection that hands on a scalar or a `variant` it was lent, as
  `fn same(p: &mut i32) -> &mut i32 { yield &mut p; }` does, is an error to call
  with a field, `same(&mut c.n)`. So is one that yields the payload a pattern
  binds, where the payload is of such a type.
- A struct pattern on a cell, `let { value } = c`, is an error.
- `&mut f().value`, where `f` returns a cell of a value replaced on assignment,
  is an error when lent to a function that replaces it.
- A cell of a bare `null` inside a generic `struct`, given where the same
  `struct` of an `Option<T>` is expected, panics the compiler.
- `for let x of cells[0].value`, where the cell holds an iterator of a type
  replaced on assignment, is an error.
- `for let [n, name] of &mut pairs`, where a binding is of a type replaced on
  assignment, such as an `i32`, is an error.
- `for let v of &mut t`, where `t` is a tuple, lends each element by `&`, so a
  write through `v` is an error.
- A closure written as `&|…| …` is lent what a lent name it reads names, rather
  than copying it. A write the same call makes to that place is then seen by
  the closure, as in `self.index.find(&mut self.rows, &|i| self.same(i))`.
- A function generic over `T` may copy what a `&T` lends it, so
  `fn keep<T>(x: &T) -> T { return x; }` hands back a closure that was only
  lent.
- A `for` over `&xs` reads the length and the storage of `xs` again each turn
  where its body makes a call the optimizer does not see into. Nothing may write
  a variable `xs` there, so the reads could leave the loop.
- A `for` over `&c` lends the elements of a sequence indexed by `i32` alone. The
  values of a map are walked as copies, so those of an affine type are not
  walked at all.
- A template holds the value of each hole, and an affine value has no copy to
  hold. So `${conn:?}`, which renders today, has no rule here.

## Supersedes

- [Writable References](./wep-2026-11-27-writable-references.md)
- [Reference Representation and Mutation Write-Back](./wep-2026-06-13-reference-representation.md)
- [Iterator Reference Model](./wep-2026-07-05-iterator-reference-model.md)
- [Reference Liveness and Assignment to a Referenced Place](./wep-2026-10-13-referenced-places.md)
- [A Reference Is Read Only Where the Syntax Shows It](./wep-2026-12-19-reference-reads.md):
  its rules on references. A relation still compares one type, and a string
  literal is still a `StrSlice` where one is expected.
- [Value Semantics and Reference Retention](./wep-2026-01-12-value-semantics-and-retention.md):
  its rules on retention. Value semantics stand.
- [Affine Types](./wep-2026-10-17-affine-types.md): what it says of references,
  and the implicit move. Affine values and their drops stand.
- [Closure Implementation](./wep-2026-01-16-closure-implementation.md): capture
  of the variable itself, and `fn mut`.
- [Indexing Traits Design](./wep-2026-01-20-indexing-traits.md): every trait but
  `IndexAssign`.
- [Associated Type Bounds](./wep-2026-12-19-associated-type-bounds.md#the-indexing-traits-on-one-element-type):
  its indexing traits. Every one of them now extends `Index`, whose `Output` they
  share.

## References

- [Second-Class References](https://borretti.me/article/second-class-references/),
  Fernando Borretti
- [Mutable value semantics](https://www.jot.fm/issues/issue_2022_02/article2.pdf),
  the design behind Hylo
- [Research: Swift's Ownership Decisions](./research-swift-ownership.md)
- [Research: Rust Reference Semantics Edge Cases](./research-rust-reference-semantics.md)
