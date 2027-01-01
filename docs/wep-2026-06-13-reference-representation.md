# WEP: Reference Representation and Mutation Write-Back

> Superseded by
> [WEP: Second-Class References](./wep-2026-12-22-second-class-references.md):
> a `&mut` names a place for as long as the syntax shows, and is no handle a
> program can hold.

## Context

Wado has no raw pointers and no borrow checker. A reference (`&T` / `&mut T`) is
always a GC-managed handle (see
[Value Semantics and Reference Retention](./wep-2026-01-12-value-semantics-and-retention.md)).
How that handle is _represented_ on Wasm GC has never been written down, even
though the choice differs by referent type and is what makes mutation through a
`&mut` observable at the original place.

This WEP specifies the _intended_ representation and `&mut` semantics, and
catalogs where the current implementation diverges. The divergences are bugs to
fix so the implementation conforms — not behavior to preserve. The motivating
symptom is a silent miscompile (issue #1333): a write through `&mut xs[i]` or
`&mut s.f` of certain element/field types is discarded with no diagnostic.

## Design (normative)

### The dividing line: in-place mutation vs replace-on-assign

A `&mut T` must let a write be observed at the original place. The representation
follows from _how_ the value is mutated through the reference:

- In-place interior mutation — a struct field write (`r.f = v`) or an array
  element write (`r[i] = v`). `T` is a GC object with addressable interior; the
  reference is `T`'s own shared GC handle, and the write lands on the one shared
  object. No extra cell is needed.
- Replace-on-assign — `*r = v` swaps the whole value, because `T` has no
  addressable interior to mutate through the reference. The reference must point
  at a stable heap cell that _owns_ the current value: `Box<T>`, a
  compiler-internal one-field struct `{ value: T }`. `*r` reads the cell, `*r = v`
  writes it.

The axis is mutation mode, not "scalar vs heap". A `variant` is a heap GC struct
yet is replace-on-assign (see below). Mutability (`&` vs `&mut`) is a type-level
distinction, not a representational one: a reference to a replace-on-assign type
is `Box<T>` whether `&` or `&mut`, and the box of a `&U` is the box of a
`&mut U`, at any depth.

Since both collapse onto one wrapper, the resolved type no longer says which is
which. The rewrite records the shared-`&T` origin separately, and anything asking
whether a boxed handle can be written through MUST consult that record, not the
type. A `Box<T>` parameter is the caller's storage, not a copy of it: reading it
as a by-value struct snapshots an aliased reference and loses the write.

### Classification of types

| Category                        | Types                                                                                              | `&T` / `&mut T`                                        | Mutation through the reference             |
| ------------------------------- | -------------------------------------------------------------------------------------------------- | ------------------------------------------------------ | ------------------------------------------ |
| In-place (reference types)      | `struct`; `List<T>` (raw GC `Array<T>`); `String`; `i128` / `u128`                                 | shared GC handle                                       | field / element write on the shared object |
| Replace-on-assign (value/boxed) | `primitive` (except `i128` / `u128`); `enum`; `flags`; `variant`; `fn` / `fn mut`; `&U` / `&mut U` | `Box<T>`                                               | `*r = v` replaces the box's content        |
| Handle                          | `resource` (opaque `i32`; conceptually `i32` / `externref`)                                        | see [divergence D6](#known-implementation-divergences) | replace-on-assign conceptually             |

Notes on the non-obvious entries:

- `struct`, `List<T>`, and `String` are heap GC objects whose interior is mutated
  in place, so the reference is the shared handle. (`String` content is immutable
  today, so no `&mut` write applies — but a reference to it is still the shared
  handle, never a box.)
- `variant` is a GC struct, yet replace-on-assign: its case subtype hierarchy has
  no fixed mutable field to deref-assign into, so `*e = E::B(99)` replaces the
  whole variant value. Hence it is boxed.
- `fn` / `fn mut` are funcref-backed values; `*r = other_fn` replaces, so they are
  boxed. A closure is an immutable GC object that copies share, so it cannot
  stand for the place holding it; the box is that place. `ref_eq(&f, &g)`
  therefore compares places, and a closure's own identity stays unobservable.
  (Note: the issue #1333 enumeration omits `fn`; the implementation boxes it —
  see [D3](#known-implementation-divergences).)
- A reference has no interior either: `*rr = &y` through a `&mut &T` rebinds
  the variable holding the reference. So `&&T` / `&mut &T` is a `Box` holding the
  inner handle, and a reference is no `RefMut`: `IndexRefMut` hands out no
  `&mut` to an element that is a reference. A write through such an element
  (`l[0].a = 5` on a `List<&mut P>`) lands in its referent, so the `IndexRef`
  reading the element is no refusal.
- `i128` / `u128` are GC structs (a low/high `i64` pair), so they are treated as
  `struct` (shared handle), and are deliberately excluded from boxing despite
  their scalar value semantics.
- `resource` is an opaque handle (`i32` today). Assignment replaces the handle, so
  it is conceptually replace-on-assign, but the implementation does not box it —
  see [D6](#known-implementation-divergences).

### Connecting a `&mut` to a place: the box must _be_ the place's storage

For a replace-on-assign type, a write through `&mut` is observable at the original
place only when that place's storage _is_ the box cell. The compiler establishes
this for locals via the address-taken-locals boxing pass:

- `reify` marks `TirFunction::address_taken_locals` on `&x` / `&mut x` for a local
  `x`.
- `lower::plan::boxing` promotes that local's slot from `T` to `Box<T>`; reads of
  the local auto-unbox, and `&mut x` hands out the shared box.

```wado
let mut c = Color::Red;
let r = &mut c;   // c's slot promoted to Box<Color>; r shares that box
*r = Color::Blue; // writes the box
code(c);          // reads c (auto-unboxed) -> Blue
```

A non-local place — a `List` / array element `xs[i]` or a struct field `s.f` — has
no local to promote.

### The boxed-as-value set is a single predicate

The set of types boxed by reference (the replace-on-assign category) MUST be
defined by one predicate (e.g. `is_boxed_reference_target(T)`), and the boxing
pass, the forbid rule, and the carve-out below MUST all consume that predicate.
No component re-lists the member types by hand; that is how `fn` and `flags`
already drifted out of sync (see [D2](#known-implementation-divergences)–
[D4](#known-implementation-divergences)).

### `&mut` to a non-local replace-on-assign place

- Default: a `&mut <place>` is a compile error when the place is a non-local
  location (a `List` / index element, or a struct field) whose type is a
  replace-on-assign type per the predicate. The error names the workaround:
  assign the whole element / field (`xs[i] = …`, `s.f = …`). Covers both `Index`
  and `FieldAccess` operands and generalizes (replaces) the existing partial
  primitive-struct-field guard.
- `variant` is the exception, because it is the one replace type whose _interior_
  can still be mutated through the reference: a payload write lands on the
  shared payload object. Taking the reference is therefore allowed, and the
  refusal moves to where the reference is put into storage outliving the expression that took it
  — a variable, an aggregate, a `return` — which is exactly where no write-back
  point exists.
- `&` (immutable, read-only) to such a place is permitted: it reads a snapshot
  copy, and there is no write to lose. This holds for a replace-on-assign field
  or element only. A reference to a place of an in-place type names the place,
  and an assignment to it is stated in
  [WEP: Reference Liveness and Assignment to a Referenced Place](./wep-2026-10-13-referenced-places.md).
- Carve-out: when the `&mut <place>` is a call argument to a parameter the
  callee does not retain, the
  reference provably cannot outlive the call, so it is desugared to a temp +
  write-back:

  ```text
    f(&mut xs[idx])
  ⇒ { let $mr_idx = idx;
      let mut $mr_t = xs[$mr_idx];
      f(&mut $mr_t);                  // mutates the temp's box
      xs[$mr_idx] = $mr_t;           // write-back to the place
    }
  ```

  The temp is a real local, so the address-taken boxing promotes it exactly as for
  `&mut <local>`. The forbid stays permanently for the escaping case (a retained
  param, or a `&mut` bound to a variable / returned), which has no sound
  write-back point.

In-place places — `&mut <local>` of any type, and `&mut` of a struct / `List` /
`String` reference mutated in place — are always allowed and unaffected.

What the two rules above rest on:

- `Option<T>` is a variant, so `if let Some(e) = &mut self.f` is a detached
  reference, and payload mutation through it is how the language is written:
  every gale-generated parser, `normalize_element(&mut lab.element)` at 5
  `package-gale` sites, and the `value_copy_*` fixtures. A reference-site refusal
  for `variant` deletes all of it, which is why that refusal fits the other
  replace types and not this one.
- The rule keys on the place being non-local, not on the reference escaping. A
  `&mut` rooted at a local _is_ that local's box, so a whole-value write through
  it lands even when the reference is stored in an aggregate and written much
  later: `ValueSerializer { out: &mut v }` in `core:value`, written through by
  `SerializeSeq::end`, is load-bearing across `core:value` / `core:json` /
  `wasi:http`. Only a non-local root detaches.

## Decision

- [x] The representation (in-place shared handle vs `Box<T>`) is normative, keyed
  on the in-place-vs-replace dividing line, not scalar-vs-heap.
- [ ] Extract the boxed-as-value classification into one predicate shared by
  boxing / forbid / carve-out.
- [x] Forbid `&mut` to a non-local place of `primitive` / `enum` / `flags` /
  `fn` at the reference itself, over both `Index` and `FieldAccess` operands,
  subsuming the partial primitive-struct-field guard.
- [x] For `variant`, forbid only where the reference is put into storage
  outliving the expression that took it — a variable, an aggregate, a
  `return`. The reference itself stays legal, since payload mutation through it lands.
- [ ] Ship the remaining `compile_error` fixtures: `primitive` / `enum` /
  `flags` list element. Covered today: `fn` list element, `primitive` /
  `enum` struct field, and the `variant` storing positions.
- [ ] Carve out the retention-gated temp + write-back, one call path at a time:
  - [ ] `List` index element (`&mut xs[i]`) — reuses the existing
    `index_assign` dispatch.
  - [x] struct field (`&mut s.f`) — write-back is a plain field assign.
  - [x] remaining call paths (method-call / indirect-call arguments).

Each carve-out narrows the forbid for the case it handles; the escaping case is
never carved out.

## Known implementation divergences

These are gaps between the design above and the current tree. Each is a bug to
fix to conform; none should be preserved.

- [ ] D1 — a whole-value write through a `&mut` to a non-local place is dropped
  behind `&mut *p` for every replace type but `variant`, and for two
  `variant` shapes is refused rather than written back. Probe (HEAD):

  | place, by referent and by where the reference goes                | result                   |
  | ----------------------------------------------------------------- | ------------------------ |
  | primitive / enum / flags / `fn` / reference field or element      | refused at the reference |
  | the same, behind `&mut *p`                                        | dropped                  |
  | the same, as a type parameter's field (`&mut self.v`, `v: T`)     | as a `variant`'s, below  |
  | `variant`, into a variable / aggregate / payload / `return`       | refused                  |
  | `variant`, reaching one of those through a variable               | refused                  |
  | a pattern binding of a fresh box, written whole                   | refused                  |
  | `variant` field / `&mut *p`, call argument                        | written back             |
  | `variant`, call argument at a retained position                   | refused                  |
  | `variant` element / whole capture / branch, at a written position | refused                  |
  | `variant` element as a `&mut self` receiver (`xs[i].m()`)         | refused                  |

  A pattern binds a value of a replace type through a fresh box, whatever the
  scrutinee is rooted at: a field, a tuple element, a payload, or the scrutinee
  whole. So the binding is a detached reference even under `&mut local`, and a
  generic body's instance reaches the refusal with a scalar payload. An affine
  `variant` is its own box as a field, an element or a payload, which the
  binding reaches, but a binding of the whole scrutinee is a fresh box for it
  too.

  The same operations on a value-type _local_ all work, wherever the
  reference goes; nothing else is the storage itself, since `&mut` of any other
  place re-boxes what it names — a capture and a `&mut *p` included. `variant`
  is exempt from the reference-site refusal because mutation through its
  payload lands. A rewritten call reads its callee and each of its arguments in
  source order, so a preceding one's write is not read past. A type parameter's
  field reaches the reference site as no replace type at all, so its instances
  take the `variant` rules from the write-back pass, which reads the
  substituted type.

  Both halves follow the reference, not its spelling: a variable bound to one
  carries it to whatever sink it reaches, and a whole-value write names its
  storage through a `&mut *r`, through a capture, through the `&mut`
  bindings that carry a parameter on (`let q = p; *q = v`), and through
  whatever holds the reference in between. A reference put into a value comes
  back out of any reference to that value, so a struct field, a list element
  and a call result are all routes to the storage it names, and a write through
  one replaces there. Which storage a call hands back is read off a body this
  reading does not have, so a result whose type can hold a reference is read as
  handing on every argument; naming a place the callee does not replace costs a
  redundant store, never a lost write. A closure numbers its locals in its own
  namespace, so what it replaces there says nothing about the enclosing slot of
  the same index.

  What still drops:

- `&mut *p` for every replace type but `variant`. The reference-site refusal keys
  on a `FieldAccess` / `Index` operand, so `&mut *p` slips past it. `variant`
  is covered from the other side by the write-back; the rest are not.
- A `variant` element as a call argument, where the callee neither replaces
  nor stores. `&mut xs[i]` lowers to `&mut *xs.index_ref(i)`, so its
  write-back is an `index_assign` to synthesize, and that resolves in the
  elaborator — trait impl, mangled name, recorded dispatch. A lowering pass
  reaching it would repeat trait resolution, which is why the carve-out lists
  index-element and struct-field separately. Refusing the whole shape is not
  an option either, since `normalize_element(&mut alt.elements[ei])` lands.
  A `&mut self` receiver takes the same reference, so it waits on the same
  write-back: `xs[i].m()` is refused where `m` replaces the element, and the
  call the carve-out unblocks is spelled either way.
- A call argument that _yields_ a reference (`f(if c { &mut b.l } else { &mut b.r })`), for the mirrored reason: which place it referenced is not
  known until it runs. Both want the write-back to follow the reference to
  whichever place it named — the points-to answer neither half has.
- A whole capture, where a store back would land in the closure's environment:
  closure lowering filled that with a copy of the enclosing slot, and the
  capture mode is its decision, not this pass's. A projection _through_ a
  capture is fine — it lands on the object the capture copied.

Where the callee does replace or store, all but the `&mut self` receiver are
refused rather than dropped: that code was already losing the write.

Two sinks are refused wider than the rule asks, neither gateable on a
whole-value write the way a `let` is. Rebinding (`r = &mut b.item`) is refused
even where nothing replaces through `r`, since the detached-local set is
filled in visit order and an assignment need not dominate its reads; gating it
takes that set as a fixpoint before the walk. A `break` carrying one is
refused because a labeled block's value is read from its tail alone.

The write-back stores the temp back only when the callee replaced it — the
temp aliases the place, so an unconditional store would also undo a write the
callee made through another route to the same place (`self`, a sibling `&mut`
argument), which lands on its own. A replacement is a temp that differs from
what it held bit for bit, a GC value by identity: `!=` reads `-0.0` and `0.0`,
or two NaNs, as equal.

A store back is still late for a route the callee takes after replacing.
Until the store back runs, the new value is in the temp alone, so another
route reads the old value and has its own write undone. So a call whose
callee replaces the temp is refused where another argument reaches the same
storage. That argument may be a reference on the same root, the root itself
where the root is a reference, or any reference once the root is referenced
anywhere in the body. Two reference
parameters the caller passed the same storage through are not seen:
`f(a, &mut b.opt)` inside `g(a: &mut S, b: &mut S)`, reached as
`g(&mut s, &mut s)`, still stores back over `a`'s write.

Two costs come with running the refusal after monomorphization, where the
types are concrete enough to see a `variant` behind a type parameter:

- Liveness drops unreachable functions first, so a detached reference in dead
  code is not reported. It cannot execute, so nothing miscompiles.
- The refusals reach `wado check`, which lowers, but not
  `wado query diagnostics`, which does not; and only the first per function is
  reported. Raising them where the LSP sees them takes what the callee
  retains at the call site, which only `lower::plan` computes.

- [ ] D2 — the boxed set is `TypeTable::is_boxed_reference_target`, which boxing
  and the implicit `&mut self` receiver reference both read. The forbid rule
  still carries its own list, since it excludes `variant`; stating it as
  that predicate minus `variant` is what keeps the two from drifting.
- [ ] D3 — `fn` coverage. The implementation boxes `fn` / `fn mut`, but issue
  #1333's type list omits them; any forbid written from that list would miss
  `&mut fns[i]`. The predicate (D2) is the source of truth.
- [ ] D4 — `flags`. There is no explicit `flags` arm in the box predicate; it
  works only because `flags` lowers to its `u32` primitive earlier. Make the
  predicate name `flags` explicitly.
- [ ] D5 — overloaded `ResolvedType::Enum`. A standalone `enum` and a variant's
  payload-less case subset are both `ResolvedType::Enum`, disambiguated only by
  `name ∉ variant_names`. This overloading is fragile and a latent bug source;
  a distinct representation for variant-case discriminants should be
  considered (possibly as separate work).
- [x] D6 — `resource`. Settled by
  [WEP: Affine Types](./wep-2026-10-17-affine-types.md#an-affine-value-is-an-object-and-a-place-is-a-nullable-reference-to-it):
  an affine resource is boxed, and the box is its object, so `&mut resource`
  is a reference to the box and `ref_eq` compares boxes.
- [x] D7 — whole-value `*ref = v` write-back for `List<T>` and tuples. An in-place
  `&mut T` makes `*r = v` a field-wise write-back onto the shared handle,
  lowered by `try_expand_deref_aggregate_assign`. That expansion only
  recognised `ResolvedType::Struct` (`String`, and monomorphized generics like
  `TreeMap<K,V>`), so `List<T>` and tuples (`[A, B]`) — in-place
  `GenericInstance`s that are never monomorphized into their own struct — fell
  through and the assignment was silently dropped at every opt level
  (`*xs = []` was a no-op). Fixed by decomposing `List<T>` through its
  canonical `SeqField` `{repr, used}` layout and a tuple through its positional
  fields, both with concrete element types.
- [x] D8 — `*ref = v` did not deep-copy the RHS. The write-back decomposition in
  `try_expand_deref_aggregate_assign` moved the RHS's fields into the shared
  handle without a value copy, because deref-expansion `Let`s are synthesized
  after `value_copy::insert`'s walk and `wrap_value_copy_operand` found no
  registered helper for the referent type at that site. So `*r = v` aliased
  `v`'s interior — e.g. `*list_ref = other; other[0] = 9` also mutated the
  referent's element. Fixed by seeding a copy helper for the deref-target RHS
  type in the `analyze` walker and requesting the copy at the expansion site
  through the fold's `should_wrap_value_copy` predicate, so a live RHS is
  copied while a fresh / moved one (`*xs = []`/literal cases) stays free with
  no copy inserted at all.
  Note: a _separate_ pre-existing gap remains — a tuple literal does not copy
  its element variables (`a = [inner, 1]; inner[0] = 9` mutates `a.0`), which
  is tuple-literal construction, not deref-assign, and is out of scope here.
- [ ] D9 — a `&mut` of a global of a replace type. A global's storage is no
  local, so no box is its storage: the call is lent a temp that is stored back
  into the global once it returns. A route to the global the callee takes
  itself, by its name, reads the value from before the call and has its write
  undone by the store back.

## Consequences

### Positive

- The representation is documented and normative, with one stated axis
  (in-place vs replace) instead of folklore.
- The silent miscompile becomes a compile error, then progressively a working
  write-back for the sound cases — across _all_ replace types, including `fn`,
  because forbid/carve-out derive from the shared predicate.
- The carve-out reuses the existing retention analysis and local-boxing machinery;
  no new runtime representation, allocation, or indirection.
- A single classification predicate removes the fn / flags drift class of bug.

### Negative

- A value-type `&mut` whose param is retained, or one bound / returned
  outside a call, stays forbidden. Workaround: assign the whole element / field,
  or restructure functionally. This is the genuinely-unsound case under the
  current representation.
- `&mut` representation visibly depends on whether the referent is in-place or
  replace-on-assign; generic code over `&mut T` is monomorphized per `T` (already
  true today — this WEP only records it).

## References

- Issue #1333 (closed in favor of this WEP)
- [Value Semantics and Reference Retention](./wep-2026-01-12-value-semantics-and-retention.md)
- [Closure Implementation](./wep-2026-01-16-closure-implementation.md)
- [Indexing Traits Design](./wep-2026-01-20-indexing-traits.md)
- [Variant Wasm GC Representation](./wep-2026-02-08-variant-representation.md)
- [128-bit Integer Types (i128/u128)](./wep-2026-01-24-i128-u128-types.md)
- [The Sequence Family — `Array<T>` / `List<T>` / `Slice<T>`](./wep-2026-06-02-sequence-family.md)
