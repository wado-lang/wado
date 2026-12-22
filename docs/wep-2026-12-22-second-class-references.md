# WEP: Second-Class References — `&` Lends, and Is Not a Type

> I wanted & to be a "second-class" parameter-passing mode, not a first-class
> type, and I still think this is the sweet spot for the feature.
>
> — Graydon Hoare, the creator of Rust, quoted in
> [Second-Class References](https://borretti.me/article/second-class-references/)

Status: proposed. Nothing here is implemented, and the specification still
states the model this replaces.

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
where nobody can tell. Only the third job is left, together with a way to be
certain that no copy is made. Neither needs a type.

Borretti lists what second-class references cost a language. Most of it is the
cost of losing the first two jobs:

| The cost he names                        | In Wado                                                              |
| ---------------------------------------- | -------------------------------------------------------------------- |
| An iterator cannot store a reference     | It stores the collection, as a value                                 |
| A function cannot return a reference     | It returns a value, or [projects](#a-projection-lends-a-part) a part |
| Trees and graphs become pools of indices | A tree is a value, and a graph holds [`Shared<T>`](#sharedt)         |
| An interned string needs its pool        | A `StrSlice` is a value                                              |
| What a closure may capture is unclear    | A [lent closure](#closures) follows the one rule                     |

## Decision

Four ideas cover everything:

| Idea        | What it is for                               |
| ----------- | -------------------------------------------- |
| A value     | the default; a copy is made only when needed |
| A lend      | access to a place for a while: `&`, `&mut`   |
| A move      | handing a value over: `move`                 |
| `Shared<T>` | the one mutable object with several holders  |

### `&` and `&mut` are syntax

A lend gives access to a place until a point the syntax fixes. It is written in
these positions and no others:

| Position                 | Example                                   | The lend ends          |
| ------------------------ | ----------------------------------------- | ---------------------- |
| A parameter, an argument | `fn f(p: &T, q: &mut U)`, `f(&x, &mut y)` | when the call returns  |
| A receiver               | `&self`, `&mut self`                      | when the call returns  |
| A pattern's scrutinee    | `if let Some(p) = &mut x { … }`           | at the end of the arm  |
| A loop's iterable        | `for let v of &mut xs { … }`              | at the end of the turn |
| A projection's result    | `fn last(&mut self) -> &mut T`            | with the use of it     |

A `fn` type states the same modes: `fn(&T, &mut U) -> V`.

Everything else is an error, and the diagnostic names what to write instead:
`let r = &x`, a field of `&T`, `List<&T>`, `Option<&T>`, `&&T`, a type argument
of `&T`. What was lent cannot be kept.

A lent name is the place itself, and has the place's type. There is no
dereference, so `*` is no longer a unary operator:

```wado
fn bump(n: &mut i32) {
    n += 1;          // not `*n += 1`
}
```

A program written this way means what it means in Rust. What Wado leaves out is
refused rather than given another meaning.

One rule holds for every type: a `&mut` is the place for as long as the lend
lasts. An implementation passes a `struct`'s object, and passes an `i32` in and
returns it beside the result. A program sees no difference.

### A lend never copies

This is a promise, not an optimization. `f(&x)`, a `&self` call, a scrutinee, a
loop over `&xs` and a projection make no copy of the value they lend.

`&T` and `T` therefore say different things for a copyable type too. A `p: &T`
looks at the caller's value, and a `p: T` receives a value of its own.

### `move` hands a value over

`move x` gives the value away without a copy, and a later use of `x` is an
error:

```wado
let ctx = Ctx { names: move names, depth: 0 };
```

An affine value moves without the word, as it does today.

### Other copies are elided where possible

`f(x)`, `Ctx { names }` and `return self.items` copy in meaning. The compiler
elides what it can, and the specification promises nothing about it at first.

The promises then grow:

1. An elision that has proved stable enters the specification as "this does not
   copy". It qualifies only if a reader can tell from the source that it
   applies. "Where the analysis can prove it" does not.
2. A promise is never withdrawn, and a fixture holds each one.

The first two candidates are a value passed to a parameter its callee only
reads, and a value at the last use of its variable.

A value that is stored and then still read, with neither side writing it, stays
best effort. Code that must be certain lends it, moves it or shares it. The
compiler reports the copies it left as remarks. No attribute turns a remaining
copy into an error, since the optimizer would then decide which programs
compile.

### A projection lends a part

A function whose result is a lend ends in `yield` instead of `return`:

```wado
impl<T> Stack<T> {
    fn last(&mut self) -> &mut T {
        yield &mut self.items[self.items.len() - 1];
    }
}

stack.last().count += 1;
```

The caller uses the part, and then the projection resumes after its `yield` and
finishes. A write is back in place by then, whatever the type. Each path yields
once or diverges. The result appears only where a lend may, so it cannot be
kept. Every exit from the caller's use finishes the projection: its end, a
`return`, a `break`, a `continue` and a `?`. A trap does not.

Indexing becomes one trait with a reading and a writing projection, in place of
`IndexRef`, `IndexRefMut`, `IndexValue` and `IndexAssign`. `map[k].push(x)`
looks `k` up once.

### Iterators and slices are values

An iterator holds the collection it walks, and yields values:

```wado
struct ListIter<T> { xs: List<T>, at: i32 }
```

A `Slice<T>` and a `StrSlice` are values too. A write to the collection or the
string they came from does not show through them. The write copies the storage
when it must.

`for let v of &xs` and `for let v of &mut xs` lend one element a turn, through
the index projection, and copy nothing. No iterator adapter takes a lend, so an
affine collection is walked by `for` or by a function taking a lent closure.

### Closures

A closure is lent or it is a value, and that decides what it captures:

- A closure expression passed to a `&fn(…)` or `&mut fn(…)` parameter captures
  places. It reads and writes the variables it names. Its callee cannot keep it.
- Any other closure is a value. It captures values, taken where it is written,
  and assigning to a capture is an error. Closures that share state hold a
  `Shared<T>`.

### `Shared<T>`

`Shared<T>` is for what a value cannot say: several holders of one mutable
object. A signal copied into two closures and a graph with a cycle need it.

It is an ordinary `struct` in the prelude but for one mark, which the compiler
knows and only the prelude may write. The name of the mark is provisional:

```wado
#[identity]
pub struct Shared<T> {
    pub value: T,
}
```

The mark means that a copy is the same object. So a deep copy stops there, a
write to `value` needs no `mut`, and neither `Hash` nor `Serialize` is derived.
Everything else is a plain field and plain `impl`s:

```wado
let hits = Shared::new(0);
let same = hits;
same.value += 1;       // hits.value is 1
bump(&mut hits.value); // lent as any place is
```

`ref_eq` takes two cells and nothing else, since only a cell has an identity.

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

What a local variable holds has no other route to it, so the source decides,
and the rule is complete. In one call, or inside one scope, a place lent by
`&mut` may not be used by an overlapping path, and one lent by `&` may not be
written by one. A lent closure lends what it captures. Two fields of one value
do not overlap. Two elements do unless their indexes are different constants.

A `Shared<T>` and a `global` can be reached from anywhere, so the whole program
is analysed:

- A call that certainly writes what it was lent is an error.
- A call that may do so warns.
- What the analysis leaves is unspecified: a read sees the value from before or
  after the write, and never anything else.

An error rests on certainty alone, so a better analysis turns a warning into an
error only for a program that was already wrong.

## Declined

- `&T` as sugar for `Box<T>`. If the box copies `x`, a write through `&mut x`
  never reaches `x`. If it shares with `x`, every alias of today comes back.
- `inout` in place of `&mut`. Rust's spelling now means what it means in Rust,
  and existing declarations keep it.
- `class`. All it adds to `Shared<T>` is a shorter way to write the same thing.
- `Box<T>` as the name of the cell. A Rust `Box` has one owner, and cloning it
  makes another box. The nearest Rust type is `Rc<RefCell<T>>`.
- `&T` in fields only. It brings back retention, and with it the analysis this
  removes.
- A check at run time in every build. It costs every write to a cell for a case
  the analysis mostly settles.

## What it costs

- A `struct` holding a `&` or a `&mut` is redesigned by hand. It owns the value,
  takes the lend at each call, or holds a cell.
- Turning a `&T` field into a `T` may add a copy where the source is read again.
- A stored closure that writes a variable moves the variable into a cell.
- Code that shares state writes `.value`.

## Roadmap

- [ ] The parts that carry risk are written in the new form as a trial: the
  iterators of `List`, the index of `HashMap`, `StrSlice`, `core:serde`, Rill's
  `Signal`, and a part of Gale that stores references.
- [ ] The specification states every rule above.
- [ ] Projections exist, and indexing is one trait.
- [ ] `move` exists.
- [ ] `Shared<T>` is a `struct` with `value`.
- [ ] Closures are lent or are values.
- [ ] Iterators and slices are values.
- [ ] The corpus holds no stored or returned reference, one package at a time.
  Each package is benchmarked before and after, and what became slower picks
  the next elision to improve.
- [ ] A reference is no type: the unary `*`, `RefMut`, reborrowing, the affinity
  of `&mut`, the operators on references, `stale_reference` and `lost_write` are
  gone.
- [ ] The analyses that existed for stored references are deleted.
- [ ] The first promises of no copy enter the specification.

## Known gaps

Each is a choice this decision leaves open:

- Whether a build that checks contracts traps where the analysis can neither
  prove nor rule out a write to a lent cell. Without that, such a write goes
  unreported beyond its warning.
- Whether a closure expression passed to a `&fn(…)` parameter writes the `&`:
  `xs.sort_by(&|a, b| …)` is consistent, and `xs.sort_by(|a, b| …)` is what
  reads well.
- Whether a function calls a projection it was given as a value, which needs a
  `fn` type that returns a lend.
- What `==` on two cells compares. Comparing what they hold is today's rule.
- How a place lent across a suspension point of an `async` function is judged,
  since another task may write a cell meanwhile.

## Supersedes

Once the roadmap lands:

- [Writable References](./wep-2026-11-27-writable-references.md)
- [Reference Representation and Mutation Write-Back](./wep-2026-06-13-reference-representation.md)
- [Iterator Reference Model](./wep-2026-07-05-iterator-reference-model.md)
- [Reference Liveness and Assignment to a Referenced Place](./wep-2026-10-13-referenced-places.md)
- [A Reference Is Read Only Where the Syntax Shows It](./wep-2026-12-19-reference-reads.md):
  its rules on references. A relation still compares one type, and a string
  literal is still a `StrSlice` where one is expected.
- [Value Semantics and Reference Retention](./wep-2026-01-12-value-semantics-and-retention.md):
  its rules on retention. Value semantics stand.
- [Affine Types](./wep-2026-10-17-affine-types.md): what it says of references.
  Affine values, their moves and their drops stand.

## References

- [Second-Class References](https://borretti.me/article/second-class-references/),
  Fernando Borretti
- [Mutable value semantics](https://www.jot.fm/issues/issue_2022_02/article2.pdf),
  the design behind Hylo
- [Research: Swift's Ownership Decisions](./research-swift-ownership.md)
- [Research: Rust Reference Semantics Edge Cases](./research-rust-reference-semantics.md)
