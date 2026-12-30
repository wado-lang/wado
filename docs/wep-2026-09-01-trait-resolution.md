# Trait Resolution — One Order, Written Down

## Context

`docs/spec-traits.md` says coherence guarantees that "for every `(Trait, Type)` pair,
there is at most one `impl Trait for Type` that can apply."

That is false, and the orphan rules do not make it true. Both impls below are
legal, local, and apply to `Point`:

```wado
impl<T: Limit> Describe for T { … }
impl<T: ReflectStruct> Describe for T { … }

struct Point { x: i32 }
impl Limit for Point { … }          // Point satisfies both bounds
```

Several impls applying is not a defect. A trait is meant to carry several value
blankets: `Inspect`, `Serialize` and `Deserialize` each derive over the four
reflection kinds. What the language needs is a _selection order_, and until this
WEP it existed only in `select_trait_match`'s `sort_by`. Its rules were spread
across four WEPs, with one recorded in none of them:

| Rule                                        | Recorded in    |
| ------------------------------------------- | -------------- |
| Non-variadic beats variadic                 | WEP 2026-03-14 |
| Bounds separate two variadic impls          | WEP 2026-03-14 |
| A newtype's own impls select for it first   | WEP 2026-06-25 |
| Two traits, one method name, is ambiguous   | WEP 2026-07-31 |
| Locality — a local impl beats a foreign one | nowhere        |

This WEP drops locality from the order.

Issue #1932 was a missing rank, found by reading the sort because no document
stated the order.

The WEPs that keep a rule, and where each lands in the order:

- [Variadic Type Parameters](./wep-2026-03-14-variadic-type-parameters.md): rank 0
- [Trait Derivation Policy](./wep-2026-06-25-trait-derivation.md): rank 1
- [Overload Resolution](./wep-2026-07-31-overload-resolution.md): arguments,
  and the two-trait ambiguity
- [Library-Defined Derivation over `Reflect*`](./wep-2026-06-13-reflect-derivation.md):
  the `Reflect*` eligibility gate
- [Super Traits](./wep-2026-07-27-super-traits.md): what a specificity rank
  would read

## Decision

One order, stated here. Every other WEP that owns a rule keeps it and links here
for its place in the sequence. The implementation cites this document instead of
being the only place the order is written.

### Where the order applies

The order governs the trait-impl step of a _method call_ `recv.m(args)`. Method
lookup reaches it after two steps that are not part of it, and three other
dispatch paths select without it:

| Step or path                                  | What selects                                                              |
| --------------------------------------------- | ------------------------------------------------------------------------- |
| Inherent method (`impl Type { fn m }`)        | Shadows the trait methods of that name at its link and every link past it |
| A reference receiver's `&T` impls             | Ranked ahead of the base type's, concrete before blanket                  |
| Trait impls on the receiver                   | The order below                                                           |
| A type parameter's bounds (`T: Tr` in a body) | The first bound declaring the method; two or more is an ambiguity error   |
| `Type::m(recv, args)`, `m` taking a receiver  | What `recv.m(args)` selects                                               |
| `Type::m(args)`, `m` receiver-less            | The static-call walk (WEP 2026-09-06)                                     |
| Operators and indexing                        | The operand's type, unique-or-error (WEP 2026-07-31)                      |

These paths do not yet follow this order: see Known gaps.

An inherent method shadows by link, the way rank 1 ranks: a trait impl the
newtype's author wrote answers before an inherent method its base declares. A
link is one newtype of the chain with the references to it, so an inherent
`fn m(&self)` on `P` also shadows `impl Tr for &P`. Rust reaches the same
answers, since it looks a method up by the receiver type at each autoderef
step and puts inherent before trait within a step (issue #2650).

Two inherent blocks that reach a common receiver may not both define one method
name. An inherent method carries no trait contract that could rank the two, so
the second is a duplicate definition, reported where it is written
(`impl_inherent_overlap_duplicate_error.wado`). Blocks that reach no receiver in
common may share a name (`impl_inherent_disjoint_same_method.wado`).

A call in a generic body is selected again at each instance. The body is checked
against the impl its own frame selects, and an instance with an impl written for
it takes that impl instead. This holds for a method call and a static call alike
(`impl_concrete_instantiation_wins_in_generic_body.wado`).

### A bound's trait arguments

A bound writes its trait's arguments in the body's own parameter space, so what
they name is settled at the instantiation, not where they are written. `T: Make<U>` reaches `impl Make<String>` once the call settles `U` to `String`, and
`T: Make<T::Base>` reaches it once `T = UserName` makes `T::Base` the `String`
that impl binds. A call through the bound therefore lands on the same impl the
bound check held the type to.

The arguments travel as part of the trait's name. A projection travels there as
a base, a member, and the trait declaring it, never as a spelling: substituting
the base of a spelling would mean splitting the spelling back apart, and no
split is correct in general. The declaring trait is there because two traits may
bind one member name on one type
([Declaration Identity](./wep-2026-08-12-declaration-identity.md)).

Substitution reaches every position a type stands in, so a projection nested
inside an argument is answered as one standing alone is: `Make<List<T::Base>>`
reaches `impl Make<List<String>>`. A position whose base the frame does not bind
stays as written; an instance still inside a template needs that. A function
type is the exception, and Known gaps says what it costs.

### The candidates

A call's candidates come from three places.

First, the impls whose target reaches the receiver anywhere along its newtype
chain: an impl written for the receiver's own type, for one instantiation of it
(`impl Tag for Box<i32>`), for some of its instantiations
(`impl<T> Tag for Pair<T, i32>`), or for its head (`impl<T> Tag for Box<T>`).

A target reaches a receiver when every position it pins holds the receiver's
argument there. A type parameter takes one type wherever the target writes it,
at any depth. So `impl<T> Tag for Pair<List<T>, i32>` reaches
`Pair<List<u8>, i32>`, and `impl<T> Tag for Pair<T, T>` does not reach
`Pair<i32, i64>` (`impl_target_nested_param_trait.wado`,
`impl_reach_repeated_param_error.wado`). Every dispatch path asks this one
question, so a block written for other arguments is never a candidate.

Second, every _value blanket_ whose receiver-parameter bounds the receiver
satisfies. A value blanket is `impl<T: Bound> Tr for T`, and its receiver
parameter carries at least one bound: an unbounded `impl<T> Tr for T` names no
condition that could select it, so it is rejected where it is written rather
than accepted and never reached.

Third, every _reference blanket_ (`impl<T: Bound> Tr for &T`) whose bound a
reference receiver's referent satisfies. It ranks below a concrete `&T` impl
and above any impl on the base type.

All three lists are then gated on scope, below.

The compiler accepts a method an impl block declares beyond its trait's, and
`core:cbor` calls one on `self`; whether the language keeps that is undecided
(wado-lang/wado#1959). Selection reads the block's own names beside the
trait's, so such a method is a candidate through that impl alone
(`trait_impl_only_method.wado`).

`()` is the unit type, not the empty tuple `[]`, so an impl for `[..T]` is
never a candidate for it. Its traits are implemented for `()` directly
(`trait_unit_eq_ord.wado`).

An anonymous struct is a shape no impl can name, so only a value blanket over
its `Reflect*` facts reaches it, and every shape reads the same to the order
(`reflect_anon_struct.wado`).

Two impls of one `(Trait, Type)` pair are rejected where the second is written,
in one module or in two modules of one package. No rank distinguishes them, and
a package compiles whole, so the check needs no open-world reasoning.

### Scope

A trait's methods are candidates at a call site only where that trait's
_declaration_ is in scope. Where the impl was written does not matter; impls
stay globally visible, and one in a module the caller never named still answers
once the trait is imported.

A declaration is in scope when the calling module declares it, imports it by
name or by alias, imports it through a `pub use` re-export, or when it is one of
the prelude's. The prelude is the only exemption in the language: every other
top-level symbol a module names must be imported, and a trait is no different.
`Display`, `Eq`, `Inspect`, `IntoIterator` and the operator traits therefore
carry no import burden and nothing else is auto-used. Importing a _type_ brings
none of the traits its impls mention.

Syntax a trait gives its meaning, such as an operator or a `for` loop, asks that
trait alone and needs no import. Its candidates are that trait's impls whatever
the module names, so it works under `#![no_prelude]` too.

A bound is a name like any other, so `T: Sub` requires `Sub` imported and
reaches `Sub`'s own methods. A supertrait is a second name: a body calling
`Base`'s method through `T: Sub` imports `Base` as well, exactly as it would to
write `T: Base`. The bound states which contract `T` satisfies, not which names
the body may leave unwritten.

The rule exists so that a reader can resolve a call from the imports alone.
Without this gate a library's new blanket reaches every receiver in the program
and silently changes what downstream calls mean. Scope confines it to the
modules that imported the trait.

An unused-trait-import warning belongs to
[Unused Diagnostics](./wep-2026-05-16-unused-diagnostics.md) rather than here,
with one constraint this decision imposes on it: a trait imported only to enable
a dispatch never appears in an expression, so the check must count enabling a
dispatch as a use. A check that reads the source alone will tell the programmer
to delete the import that makes the module compile.

Lookup keeps searching outside the scope, for the diagnostic alone. When the
scoped candidates are empty and the unscoped ones are not, the call is an error
naming the trait that would have answered and the import that would enable it:

```text
no method 'shout' on 'String' in scope: 'Loud' declares it and is not
imported here; add `use { Loud } from "./lib_a.wado"`
```

### The order

Candidates are ranked.

#### Rank 0: variadic yields to non-variadic

Within one trait at one argument list, a variadic impl
(`impl<..T> Tr for [..T]`) is dropped when a non-variadic one is present. The
rule stays inside one trait, so a foreign blanket for trait `A` never displaces
a local variadic impl of trait `B` (WEP 2026-03-14 §5 Rule 1).

#### Rank 1: the newtype before its base

The search runs down the newtype chain and stops at the first level that
answers. A newtype is a type distinct from its base, so everything written for
it selects before anything written for the base (WEP 2026-06-25), and no later
rank can reach past a level that answered.

Depth is the level a candidate is selected _at_, so it covers both shapes: an
impl whose target is the newtype sits at 0 and one targeting the base at 1, and
a blanket sits at the level its bounds hold at.

A reference does not interrupt the chain. The newtype is always preferred, so a
call on `&W` visits `&W` and `W` before it reaches the base at all, and only
then `&Inner` and `Inner`. Within one level the reference precedes its pointee,
which is what ranks a `&T` impl ahead of the pointee's. `for let b of &bag` over
a newtype of `List<u8>` therefore takes the newtype's own impl where it has one
and the base's `impl<T> IntoIterator for &List<T>` where it does not
(`newtype_for_of_iteration.wado`).

A newtype over a reference (`type H = &mut T`) goes on past its base to `T`,
since a call on it is the reference's call. Inherent methods already reached
`T`, so stopping at `&mut T` left the trait methods alone unreachable
(`newtype_over_mut_ref_inherits_trait_methods.wado`). Only a reference a newtype
wraps leads on: the solver's chain for `&&T` ends at the inner `&`, and
dereferencing a receiver stays the method call's own pass.

A blanket's depth is measured over the whole derivation, not just its first
step. Take `impl<T: Base> Derived for T` answering `T: Derived`. That bound sits
at the depth the blanket's own bound holds at. A chained blanket therefore does
not report the base's bound as the newtype's.

The walk keeps the same subject throughout. If it reaches a `(type, trait)` pair
twice, that bound grounds nothing, so the walk answers no. Dispatch's query
answers the same repeat by the same rule, with one exception: a repeat with a
member descent between the two askings is a recursive type
(`struct Node { next: Option<Node> }`), the well-founded structural case, and
answers yes.

#### Rank 2: the least general impl

Within one level, among one trait's impls, the impl that names the most of the
receiver answers. Impls of two traits at one level are the two-trait ambiguity
below whatever they name. A target is one of three, least general first:

| Generality | Target                       | Example                                                                              |
| ---------- | ---------------------------- | ------------------------------------------------------------------------------------ |
| exact      | mentions no type parameter   | `impl Tr for Point`, `impl Tag for Box<i32>`                                         |
| head       | mentions one, but is not one | `impl<T> Tag for Box<T>`, `impl<T> Tag for Pair<T, i32>`, `impl<T: Bound> Tr for &T` |
| any        | is a bare type parameter     | `impl<T: Bound> Tr for T`                                                            |

An impl written for the receiver defines the exact function the call names, so a
foreign `impl Tr for Point` beats a blanket written here. One written for the
receiver's head still names the receiver's own type constructor, where a value
blanket names only a condition the receiver happens to meet.

Both steps carry weight. Exact over head is `spec-traits.md`'s "Specific Impls Win":
`impl Tag for Box<i32>` beside `impl<T> Tag for Box<T>` answers for `Box<i32>`
and the head impl answers for the rest (`impl_trait_exact_over_partial_head.wado`).
Head over any lets a blanket sit beside the impls written for the types it also
covers: without this step, a type with its own impl of a trait that a blanket
gives every implementor of another trait is the blanket ambiguity below
(`assoc_type_of_reference_own_impl_outranks_blanket.wado`).

Generality reads the target and nothing else. Which bounds an impl carries is
not part of it — see specificity, below. How many positions a head impl pins is
not part of it either, so `impl<T> Tr for Pair<T, i32>` and
`impl<A, B> Tr for Pair<A, B>` tie at `Pair<String, i32>`.

#### Rank 3: anything left is ambiguous

Three shapes are reported, described below.

Every rank reads only how a candidate relates to the receiver. Where the impl
was written is not read at all: two candidates that tie at rank 2 are ambiguous
whether or not one of them is in the calling module. Ranks 1 and 2 exist so that
where the reader stands never decides what a program means. The escape is one
line: an impl written for the receiver, which names the body that runs for
every reader.

This rejects one pattern: overriding a library's blanket with a second blanket
of your own. Under this rule the two report for exactly the types that satisfy
both bounds; write `impl Tr for YourType` instead. That is the strict side taken
on purpose, and a concrete consumer of the pattern is reason to reopen it.

Specificity is not a rank either. When one blanket's bounds imply another's
(`impl<T: A + B>` beside `impl<T: A>`, or `impl<T: Ord>` beside `impl<T: Eq>`
under `Ord: Eq`), the pair is rank 3; the narrower one is not preferred. Which
associated-type bindings a caller sees when a narrower impl binds them
differently is the specialization soundness question, and answering it with a
rank would decide it by accident. The escape is the impl rank 2 puts above both.

Argument lists filter candidates before the order runs: one trait declaration at
several argument lists is an overload set, and the call's arguments choose
(WEP 2026-07-31). Distinct traits never form one.

Two same-named trait declarations from different modules are distinct traits, so
Scope above settles them: each module's `s.shout()` dispatches to the `Loud`
imported there (`cross_module_same_name_foreign_impl.wado`), and a module
importing both gets the two-trait ambiguity below.

### The three ambiguities

The three are separate diagnostics because the programmer fixes them
differently.

#### Two traits, one method name

The receiver has `impl Alpha for Item` and `impl Beta for Item`, both declaring
`describe`. They share no contract, so nothing selects. The call names the
trait: `Alpha::describe(&it)` (WEP 2026-07-31).

Rank 2 does not separate them, though rank 1 does. An exact `impl Alpha for Item`
beside a blanket of `Beta` is still ambiguous at one level. Ranking the exact
impl first would let a library's new impl of another trait change what an
existing call means, which Scope already keeps out (issue #2650). Rust reports
the same collision as E0034 for the same reason.

Blankets join the collision like any other candidate. Two traits' blankets
sharing a method name and both applying is the same question with no impl to
name, and Scope is what keeps it rare: both traits have to be imported here for
both to compete.

#### Two blankets of one trait

The receiver satisfies both bounds and nothing above ranks them. A blanket has
no name, so the call _cannot_ pin one. The only answer is an impl written for
the receiver, which rank 2 puts above both:

```text
ambiguous blanket impls of 'Describe' for 'Point': 'T: Limit' and
'T: ReflectStruct' apply, and nothing ranks them;
write 'impl Describe for Point'
```

The compiler reports this at the use site, the one place the question can be
answered. Rejecting the overlap where the impls are written would mean deciding
whether two bounds can both hold. An open world cannot decide that, since
another module may write `impl Limit` for a struct at any time. So nothing is
rejected at definition time.

The report covers one trait declaration at one argument list. Two blankets of
_different_ traits are the two-trait ambiguity above.

#### Two head impls of one trait

Two impls generic over the receiver's head both reach it, and rank 2 puts them
at one level. Like a blanket, neither can be named at the call, so the answer is
again an impl written for the receiver. Each is named by its header, bounds and
all, since two of them may write one target:

```text
ambiguous impls of 'Name' for 'Pair<String, i32>':
'impl<T> Name for Pair<T, i32>' and 'impl<A, B> Name for Pair<A, B>' both reach
it, and nothing ranks them; write 'impl Name for Pair<String, i32>'
```

This too is reported at the use site. The two impls conflict only at a receiver
both reach, and a call is where one appears
(`impl_trait_overlapping_heads_ambiguous_error.wado`).

### Eligibility gates

Ranking runs over candidates, and a bound that does not hold produces no
candidate. An impl's bound on its own parameter is read the same way wherever
the impl puts that parameter: in a type argument (`impl<T: B> Tr for List<T>`),
in a pointee (`impl<T: B> Tr for &T`), or in a pack's elements
(`impl<..T: B> Tr for [..T]`). A rigid type parameter satisfies such a bound
from the bounds in force on it and from nothing else. So `[..T]: Ord` does not
hold of `[A, B]` under `A: Inspect, B: Inspect`, and the body that wants it
says `A: Ord, B: Ord` (`trait_bound_on_rigid_param_is_checked.wado`,
`trait_error_bound_missing_on_rigid_param.wado`). A call or a struct literal
passing a rigid parameter to a bounded one asks the same question, in the
generic body rather than at an instantiation (`bound_unmet_by_rigid_param.wado`,
`error_forwarded_type_param_violates_bound.wado`). So does a type the source
writes: `Wrap<O>` under `struct Wrap<T: Tag>`, in a signature, an impl header, a
field, a local or a newtype's base, is rejected unless `O: Tag` is in force
(`error_written_type_rigid_arg_*.wado`, `written_type_rigid_arg_bounded.wado`).
An impl's target is named before its parameters' bounds are in force, so what it
owes is asked once they are.

A marker on a generic declaration is the other question and keeps its own
answer: `impl<T> Eq for Pair<T>;` asks whether the _declaration_ derives, and
its body is emitted per instantiation, so a member that is one of the
declaration's own parameters is that instantiation's to satisfy
(WEP 2026-06-25, `eq_ord_explicit_request.wado`).

A further gate decides candidacy. It is not a ranking rule:

- A newtype inherits its base's impls for dispatch. So a blanket keyed by a bound
  only the base carries is still a candidate for the newtype. Rank 1 places it at
  depth 1 rather than excluding it.

A blanket's receiver parameter is matched by position, not by spelling: a method
parameter named `T` inside the method is the method's own `T`.

### How the order is guaranteed

The order above is a specification. A `.wado` fixture pins what a program
prints, so it proves the whole pipeline agreed on an answer; it does not pin the
rule. A rank that never fires, a candidate list that quietly loses a shape, or a
cycle rule only one receiver kind exercises has no test that can name it. The
rules are therefore stated where they can be checked directly: as functions of a
self-contained value, under unit tests with no Wado source.

#### The solver's input

Selection reads `TypeId`s, `DefId`s, `ImplHeader` AST nodes and the annotate-time
`Scope`. Every one is an index into something only the pipeline builds, so a test
that wants to ask a question has to write Wado source and run the compiler to ask
it. The solver takes one self-contained value instead:

```text
Program {
  impls:  ImplId      -> { trait_, trait_args, target, params: [{ bounds, pins }],
                           origin: Written | Derived | Marker }
  traits: TraitDeclId -> { supertraits, holds_for_all, arg_defaults, on_ref,
                           methods: [MethodId], assoc_bounds: AssocId -> [TraitDeclId] }
  types:  TypeDeclId  -> { newtype_base }
  facts:  (TypeDeclId, TraitDeclId) -> { assoc: AssocId -> SolverType }
  assoc_bindings: (ImplId, AssocId) -> SolverType
  impl_methods:   ImplId -> [MethodId]
  scopes: ModuleId    -> { traits_in_scope }
  tuple:  Option<TypeDeclId>
}

SolverType = Decl(TypeDeclId, [SolverType]) | Param(u32) | Pack(u32)
           | Ref { mut, inner } | Tuple([SolverType])
           | Projection { base, trait_, assoc }
```

A declaration's kind and members are read by `derive` alone and arrive as a
`Declaration` beside the program rather than living in it. A `MethodId` is
interned by name across the program, so two traits declaring `describe` share
one and their collision is one question. Every id is a plain index, so a test
writes `TypeDeclId(0)` and the program around it, with no source and no
pipeline.

A query carries an environment beside the program: the bounds in force where the
question was asked. A generic body's `T: Tr` holds because its own signature says
so, not because any impl exists, so no query can answer from `Program` alone. A
pack's bound holds of each element, so a variadic body's `..T: Tr` answers for
the pack and for one element of it alike — an element reads as a rigid
parameter at the pack's slot (`trait_variadic_body_pack_element_receiver.wado`).
This is rustc's `ParamEnv`. It is a parameter from the start because the
annotate-time `Scope` it replaces is mutable state threaded through the
elaborator, which is hard to retrofit.

A query also carries the asking module, since scope gates candidates by what that
module imported, so no query is a function of types alone. A `Reflect*` fact
asks no module: it answers the same everywhere (WEP 2026-06-13, Visibility).

#### Derivation is impl generation

Answering a bound is not, today, an impl lookup. In the compiler `T: Tr` holds
these ways:

- `Inspect` holds for everything.
- A plain `enum` derives `Display`.
- A generic body's parameter holds by its own signature.
- A reference satisfies the reference identities.
- A primitive carries `Eq` / `Ord` and the operator items.
- A struct satisfies `Eq` / `Ord` / `Default` / serde, and a variant `Eq` /
  serde, when its members do.
- A declaration satisfies its own reflection kind.
- An impl is written.
- A blanket answers and its bound is asked in turn.

Structural derivation for a struct or variant is the one that breaks the shape.
It is asked as a _query_: "is this struct `Eq`?" walks the members and asks the
full question of each, so derivation and impl search are mutually recursive, and
a repeated `(type, trait)` pair means two different things depending on how it
was reached. Through a blanket's bound it is the ungrounded cycle and answers
no; through a member it is a recursive type (`struct Node { next: Option<Node> }`)
and answers yes. That is the two-stack problem, and it exists only because `Eq`
is modelled as an auto trait.

The solver models derivation as impl generation, as Rust's `derive` does, so
trait solving is one uniform search over impls:

- A structural trait is not special in `holds`. It is answered by impls.
- Derivation is generating an impl per _declaration_: `struct D<P1..Pn>` that
  can derive `Eq` contributes `impl<Pi: Eq, …> Eq for D<P1..Pn>`, bounded on
  the parameters its members mention. A plain `enum` or `flags` has no
  members and derives unconditionally. A newtype derives nothing; it inherits.
- Whether a declaration can derive is a definition-time fixpoint over the
  declarations, which are finite and known before any body is elaborated. `D`
  derives `Tr` when every member type satisfies `Tr` under `Pi: Tr`, asked of
  `holds` with every declaration's tentative impl in place; a declaration that
  fails is removed, until none does. Assuming and then refuting is what makes a
  recursive type derive, which is the answer the compiler gives today.
- A written impl reaching every instance of `D` blocks derivation. One reaching
  only some (`impl<T> Eq for Pair<T, i32>`) answers where it reaches, and the
  derived impl answers the rest. A marker (`impl Eq for D;`) demands
  derivation: the marker answers the bound, and the compiler's conformance
  check reports one on a declaration that cannot derive (WEP 2026-06-25).
- A `Reflect*`-bounded blanket of a structural trait
  (`impl<S: ReflectStruct<…>, ..F: Serialize> Serialize for S`) is the derived
  body's source, not a candidate. The lowering leaves it out, and `derive`
  answers per declaration. A derived impl stands for its source, so `derive`
  admits only a declaration whose reflection fact meets the source's bound on
  its kind, pins included (`Program::sources`). A marker on a declaration no
  source admits is reported the same way: serde's `FieldInputs = [..F]` keeps a
  closed struct out of both.
- `holds` reports the derived and marker impls its answer passed through. The
  caller records the bodies to emit; the solver never records one itself.

The solver then has one recursion: `holds` reaches other questions only through
an impl's bounds, so a repeated pair is always the ungrounded cycle, and the
rule is one line with unit tests. A generic instance never needs its own entry:
`List<Point>: Eq` is the prelude's `impl<T: Eq> Eq for List<T>` and the
derived `impl Eq for Point`, assembled at the query. And the derivation rule
itself is a function of declarations, under unit test: every member satisfies
the trait, under the parameters' bounds.

The remaining ways are read off a type, and each goes where it belongs:

- A primitive's `Eq`, `Ord` and operator items are impls the lowering states.
- A trait that holds for everything is a flag on its declaration, since the
  unbounded blanket that would say so is rejected.
- How a reference answers is a flag on the trait: `Eq` of itself, `Ord` never,
  and the rest by auto-deref to the pointee unless a method takes `self` by
  value or a receiverless method names `Self`. A by-value `self` reached that
  way read the referent out of the reference: a generic body handed `&mut x`
  consumed an affine `x` in place, and it dropped twice.
- A reflection kind is a fact stated of a declaration. It depends on no member's
  trait and on no module, so it answers for every instance from everywhere. It
  states the kind's member channel and, for a struct, `FieldInputs`, which a
  derivation source's pins read.
- So are the three the compiler reads off a type's shape, each holding from
  everywhere: a plain `enum`'s `Display`; `Default` for a struct whose every
  field has a default, which a generic one does not get, since a default is
  elaborated against the declaration; and `Ref` — whether a reference stands in
  for the type — with `RefMut` the same minus a variant, whose case a write
  could change, and a function. Each is stated by the compiler's own predicate,
  asked through a type standing for the head, so the fact and the query cannot
  drift. A reference satisfies `Ref` and `RefMut` of itself, which is the
  reference flag above rather than a fact.

A fact is keyed by the declaration a type instantiates, and a tuple is an
instance of the tuple declaration. It lowers to its own shape rather than to a
declaration, because an impl spells one `[..T]`, so the program names that
declaration for the lookup to reach it.

A bound says two more things than a trait. It spells no arguments
(WEP 2026-07-31), so it asks for the trait at its declared defaults, and an impl
of another instantiation (`impl Mul<Inch> for Cm` against `T: Mul`) does not
answer it: the defaults are on the trait, `Self` meaning the impl's target. And
it may pin an associated type (`T: Mul<Output = T>`): the pin is on the bound,
and the impl that answers it must bind the type as the pin says, read off the
impl's own `type Output = …`. A pin naming a parameter the target leaves
unbound (`FieldTypes = [..F]`) binds that parameter from what the answering impl
or reflection fact binds. The parameter's own bound (`..F: Arbitrary`) is then
checked of each element where the blanket is asked for, so a member that fails
it is reported at the use and not inside the blanket's body. Asking that bound
is the member descent the cycle rule above names when the pin is on a member
channel (`FieldTypes`, `CasePayloads`, `Holes`); a pin on any other associated
type (`Carrier<Item = U>`) descends into nothing, so a repeat through it does not
hold. A pin the answer binds to nothing still reads the projection, and its
parameter's bound waits for monomorphization.

#### The five questions

| Function                                            | Rules it owns                                                     |
| --------------------------------------------------- | ----------------------------------------------------------------- |
| `coherence_errors(program)`                         | a duplicate impl, an unbounded value blanket, orphans             |
| `derive(program, trait_, declarations)`             | which declarations derive `trait_`, and the impls that says       |
| `holds(program, env, ty, trait_, scope)`            | bound satisfaction, supertraits, the cycle rule                   |
| `candidates(program, env, receiver, method, scope)` | the three candidate lists, the scope gate, each candidate's depth |
| `rank(candidates)`                                  | ranks 0-3 and the ties the ambiguities report                     |

Two disciplines keep them functions rather than passes:

- A diagnostic is returned, never emitted. `rank` answers with a winner or a
  description of the ambiguity by candidate, and the elaborator turns that into a
  message with the names only `DefTable` knows. An ambiguity becomes testable for
  the same reason.
- A derivation request is returned, never recorded. Answering a bound today
  writes "synthesize `Eq` for this type" into the `TypeTable` on the way past.
  The function reports the requests its answer depends on and the caller records
  them; a caller that drops one silently loses a derived body.

Nothing flips at once. The fixture corpus is the drift detector, as
`verify_arg_synthesis` already uses it for argument synthesis (WEP 2026-07-31):
a question the solver answers is asserted against the compiler's own path in
debug builds over every fixture before the compiler's path is retired. `holds`
ran that way beside `type_implements_trait` until it answered every question the
lowering states. The lowering then grew to state every question the corpus
asks, and the compiler's own rules were deleted: `type_implements_trait` is the
solver's answer, and a question it cannot state is a compiler bug.

The growth that took:

- A function type is a name with structure, its parameters and return
  reachable by substitution, rather than one opaque spelling.
- An interface no impl names is still a trait, one no type implements.
- A type that failed to resolve holds what every type holds.
- A bound on a type declaration's arguments is checked once every declaration
  is resolved, since any module's impl may answer it.
- A supertrait clause writing `Self` is read with `Self` bound to the subject.

The bodies the solver's answer owes are what synthesis emits: `owed` closes a
structural body over its members, since the body calls the trait on each. A
late declaration is stated when its members are known. An anonymous struct and
a template shape lower as one variadic declaration each, their fields the pack's
elements, and a struct or newtype declared in a body is stated when annotate
hoists it (`trait_late_declaration_derives.wado`).

Selection has one candidate set. The order names the impls that answer, each an
impl block, or for a derived body the `Reflect*` blanket it comes from. Lookup
reads the `TraitMethodMatch` off those blocks and nothing else, so it enumerates
no impl the order will discard. A named block declares the method, or its trait
does, so it yields a match; one that yields none is an assertion in every
profile. A receiver the lowering cannot say has no trait method, since no impl
can be written for such a shape: one still carrying an inference variable, or an
error.

### Method lookup asks the order

Selection is one ordered list, so a new rule becomes a rank in it. Two calls
that differ only by declaration order either agree or report, and the report
names an impl the programmer can write.

This document states the order, and `candidates` with `rank` implement it.
Method lookup decides nothing of its own: it asks the order, materializes a
match from each impl the order names, and reports what the order tied.

Monomorphization asks the same order. At each instance it ranks the impls
reaching the concrete receiver (`instance_candidates`), and
names the call after the link of the receiver's chain the winner answers at. It
holds no selection rule of its own, so an instance runs the body the order
selected rather than one a second walk found.

Whether one impl reaches a receiver, and what each of its parameters binds
there, is the solver's answer as well (`impl_binding`). The elaborator asks it
in the asking frame, whose bounds are the solver's environment, so a projection
off the caller's own parameter normalizes as selection normalizes it.
Synthesis and monomorphization ask it in no frame. The answer is total: a header
the lowering dropped reaches nothing, as it is in no program; a receiver
position the lowering cannot say, or one the caller left off, constrains
nothing; and an answer the bridge does not build back as a type leaves its
parameter unbound. The type table matches no impl target against a receiver for
any of these questions.

An associated type of a concrete type (`<List<i32> as IntoIterator>::Item`) is
answered the same way. The solver selects the impl and normalizes what it binds
the type to (`member`), and the type table records no binding of its own. A
type parameter declared outside the asking frame is known by the bounds its
declaration writes. The table keeps the answers about a type no inference
changes, for lowering, which cannot intern a type (`member_answers`). A
signature names one before the declarations it would need are resolved
(`Self::Item` in `impl W<K>`), so a round ahead of the declaration passes
resolves every type, trait and impl header into a copy of the table and builds
the solver from it, which reads nothing else of the program. A header may
itself name what another impl binds (`impl Takes<Self::Item> for Bar`). The
first round has no solver to ask, so such a part stands as a projection, or is
refused where the trait in hand declares no such name. Where it met one, further
rounds ask the solver of the round before, until a round's solver states what
the one before did. The rounds have a fixed limit, since two bindings naming
each other may grow in each. One lowering builds every solver, from the type
table. An impl's header cannot name what that impl itself binds.

A newtype's identity includes its base, so its base is one type wherever it is
read: `Batch<Nums>` under `type Batch<T: Src> = List<T::Item>` wraps
`List<i32>`. Four rules keep it so. Every reader in the solver asks
`newtype_base`, which normalizes the base. An answer holding a newtype reads
back with that base. Every newtype is declared before any field or payload is
resolved, each after those its base or its bounds name. An instance fills its
arguments in the base the declaration resolved, whatever they are, and the
bounds where it is written answer what is left. An associated type nothing
answers there leaves the instance without a base, and is reported at the
instance: the declaration is sound at other arguments.

Questions repeat: `N<N<Nums>>` asks what `Nums` binds once for each projection
naming it, at each level. So the questions under one outermost question share
their answers, and nesting does not multiply them. An answer reached by
coming back to an open question stands only inside that question, and is not
shared.

### One resolution for every call form

Every call that reaches a trait method asks one question: does `Self: Trait<Args>` hold, through which impl, and with which value for each of that impl's parameters. The
call forms differ only in how much of the question they write. `recv.m()`,
`Type::m(recv)`, `Trait::m(recv)`, `Type::m` as a value, an operator, an index, a
call through a bound, a default method's call, and `?`'s `From` are all the same question.

Answering it in three steps (select the impl, bind its parameters, name the
instance) separately per form is what lets the forms disagree. An impl parameter
that only the trait's arguments determine (`impl<T> Put<T> for X`) showed this.
The method call bound it, while the static call, the default method and the
nested generic call each left it unbound, and the defect surfaced in codegen
as a parameter nothing substituted. The design removes the per-form steps:

1. A call records its trait reference: the trait declaration, `Self`, and the
   trait's arguments. An argument the call does not write is an inference
   variable, and the call's argument types settle it.
2. One resolver answers the reference. `candidates` and `rank` choose the impl,
   and `impl_answers` returns a value for every impl parameter, whether the
   target or the trait's arguments bind it. Selecting among a trait's argument
   lists (WEP 2026-07-31) is that same question, asked once the arguments are
   settled. It is not a ranking of its own.
3. One function names the instance from the impl block and that substitution,
   in parameter order. No call form builds a key from the receiver's arguments
   and appends the rest.
4. Monomorphization substitutes the instance's frame into the recorded reference
   and asks the same resolver, so a call in a generic body reaches the impl its
   instance's types select, by the rule its elaboration used.
5. Creating an instance asserts that every impl parameter is bound. A parameter
   left unbound is then a compiler bug reported where it arises, not an
   unsubstituted parameter reaching codegen two phases later.

A matrix of fixtures holds every call form to the same answer, one form per
fixture over one shared set of impls.

## Roadmap

- [ ] Every call form records its trait reference and asks the one resolver,
  and the per-form selection, binding and keying are deleted. Each form's
  `impl_param_from_trait_arg_*` fixture passes, and an unbound impl parameter
  is an assertion at instance creation. Done when no call form selects, binds
  or keys an instance by a step of its own.

## Known gaps

### Scope does not gate a call through a bound

A method call and a static call are gated: an impl that applies while its trait
is unimported is reported as "not imported here", naming the trait
(`trait_error_unimported_trait_method.wado`, `trait_error_unimported_blanket.wado`,
`trait_error_unimported_trait_static.wado`), and one private to another module
answers nowhere else (`trait_error_private_trait_static.wado`). A call through a
bound is not: `T: Sub` still reaches `Base`'s methods with `Base` unnamed, since
the bounds path resolves without the order (above).

- [ ] Gate the bounds path on the supertrait's declaration being in scope
  (`trait_error_unimported_supertrait_method.wado`).

### A `ForOf` state's `next` is looked up by name

A `for` loop over a `ForOf` value calls the state's `next`, which no trait
declares. The lookup is a method call's, so a state answering through
`impl Iterator` needs `Iterator` in scope. The prelude supplies it, and a
module carrying `#![no_prelude]` has to import it.

### Every effect binder is one effect

A function type carries its effects to the solver as their declarations. An
effect binder declares nothing, so `fn() with E` and `fn() with F` are one type
there. What it admits is a bound
naming one binder's function type answered by an impl naming another's.

### A variadic impl takes no parameter only the trait's arguments name

An impl on `[..T]` declaring such a parameter is refused where it is written
(`variadic_impl_target_extra_param.wado`): its instances key on the tuple's
elements alone, which leave no place for one.

### A projection off a trait parameter keeps the impl's method parameter

An impl's method takes its type parameters from the trait, read in the impl's
frame. A bound or default projecting off one of the trait's own parameters
(`fn hold<E: Conv<X::Item>>` in `trait Store<X: Iter>`) has no written form
there, so that parameter stays as the impl restates it
(`trait_method_bound_projects_trait_param.wado`). A default the trait gave it
does not reach a call through the impl.

### A ref blanket's `&self` method yields to the referent's

The order ranks `impl<T: Bound> Tr for &T` as the third candidate list, and
`candidates` names one for a reference receiver. The compiler's collection
adopts it ahead of the referent for a method taking `self` by value
(`TraitMethodMatch::answers_reference_receiver`,
`iterator_through_mut_reference.wado`), which is what
[WEP: Affine Types](./wep-2026-10-17-affine-types.md#a-by-value-self-is-a-parameter-like-any-other)
decided. For a `&self` method it asks the referent first and adopts the blanket
where the referent has no method of the name
(`trait_ref_blanket_dispatch.wado`), as
[The Order](./spec-traits.md#the-order) says. A `&mut self` method is not
adopted, so no call reaches it: the call hands an impl for a reference a copy
of the reference, and a write to `*self` would land in the copy. The prelude's
`impl<T: AsStrSlice> AsStrSlice for &T` is why: its methods forward with
`(*self).len()`, a call on a `&T`, which the blanket ranked first would send
back to itself. `candidates` still ranks the blanket first, so the elaborator
sets the solver's verdict aside for these methods. A tie among such blankets
is set aside with it, and reported only where the referent has no method of
the name: a tie between two traits
(`trait_ref_blankets_tied_behind_referent.wado`), one between two blankets of
one trait (`trait_ref_blankets_of_one_trait_tied_behind_referent.wado`), and
one between two of one trait at different arguments
(`trait_ref_blankets_at_arguments_tied_behind_referent.wado`).

It adopts one for a receiver holding one reference only. On `&mut &mut I` the
blanket's parameter would stand for `&mut I`, which the lookup does not hand
over: it hands over the pointee under every reference. The referent's method
is asked instead, and the call is refused as a by-value `self` read out past a
`&mut` (`self_by_value_through_double_mut_reference.wado`); `(*rr).take(2)`
names the reference that iterates.

What such a blanket binds an associated type to is the solver's answer, as any
impl's is. A projection off a reference normalizes before the referent
settles, so `<&mut I as Iterator>::Item` is `I::Item` inside a generic body. An
impl written for the reference itself outranks the blanket
(`assoc_type_of_reference_own_impl_outranks_blanket.wado`), and blankets that
differ only in their bounds are told apart by the bounds the referent keeps
(`assoc_type_of_reference_blanket_by_bound.wado`).

A call through a reference blanket is named by its pointee
(`ref_blanket_instance`), and its instance is keyed by every parameter, as a
value blanket's is (`blanket_impl_args`). A bound projects a parameter the
pointee does not carry, `A` in `impl<A, T: Source<Item = A>> Tag<A> for &T`
(`reference_blanket_parameter_projected_by_bound.wado`). The trait arguments
the call names settle one only the trait reference holds, `A` in
`impl<A, T: Source<A>> Tag<A> for &T`
(`reference_blanket_parameter_set_by_trait_argument.wado`).

- [x] Key a reference blanket's instance by every parameter, as
  `blanket_impl_args` does for a value blanket.

A call that names no trait arguments leaves such a parameter to its own
inference. The solver asks a bound that reads the parameter at a variable, so
the block stays a candidate, and the call owes the bound once the parameter
settles (`method_call_settles_blanket_parameter.wado`). The bound itself
settles it where one impl of the trait applies to its subject, or one bound is
in force (`Elaborator::settle_bound_args_by_sole_impl`,
`bound_one_impl_settles_its_arguments.wado`), and the expected type or a later
use does where several apply. A blanket beside the subject's own impl, or
beside a bound in force, is a second answer, whatever the order makes of the
two (`bound_blanket_beside_impl_settles_nothing.wado`). A blanket leaving its
own trait arguments open settles nothing through a bound, though a call of its
method does. A generic function's bound
and a method's own are owed and settled the same way, and a method call whose
receiver still holds a variable runs what is owed first, since a bound may be
what settles it.

A bound a call owes on the caller's own parameter is not asked in the caller's
body. `first_of(t)` under `T: Source<i32> + Source<bool>`, its result used as a
`String`, is accepted there, and refused where the caller is instantiated at a
type lacking `Source<String>`, at the callee's line.

Two blankets of one trait at different arguments are an overload set where no
concrete impl answers (`method_call_blankets_form_overload_set.wado`), so the
expected type selects between them, and one writing its trait arguments wins
over one leaving them to the call.

A type-qualified static call does not reach such a blanket: `One::make()`
through `impl<A: Default, T: Source<A>> Tag<A> for T` reports an unknown
function, where `Tag::make` selects it.

A blanket whose own trait arguments name its parameter reads a newtype subject
two ways. Under `impl<T: Marker> Source<List<T>> for T` and `type W = One`,
`w.first()` is a `List<W>`, a bound settles `Source<List<W>>` the same, and the
instance of a generic body asks `One` for `Source<List<W>>`, which it lacks.

A numeric literal argument takes the one impl's type before its default, as in
Rust: `put(&one, 1)` under `fn put<A, T: Sink<A>>(t: &T, a: A)` takes `1` as
`i64` where `One` has `Sink<i64>` alone. A call settles its literals after its
other arguments, and asks the bounds of its slots just before the default
(`Elaborator::settle_slot_bounds_by_sole_impl`). Several impls leave the
default (`bound_several_impls_leave_literal_default.wado`), and so does a
literal the type cannot take
(`bound_one_impl_leaves_unfit_literal_default.wado`). The cost is Rust's: a
second impl changes what an existing call's literal is.

The solver asks a blanket's bound at a variable only for selection
(`OpenArguments::OwedByTheCall`), where the call settles the variable and owes
the bound. A bound never reaches such a blanket with the argument open: one
that writes no argument for a parameter without a default is an error
([WEP: Associated Type Bounds](./wep-2026-12-19-associated-type-bounds.md)).

A bound's argument holding a pack (`T: Source<[..P]>`) is settled from the one
impl only where the impl's tuple has one element. A longer one leaves the pack
empty, and the bound is then refused at `Source<[]>`.

- [x] Settle a parameter only the trait reference names, at a method call and a
  static one alike.
- [x] Settle a bound's open arguments from its subject's one impl.

A bound's associated-type binding reaches the solver as an equality on the
parameter (`Env::param_assoc`). A solver projection names no trait arguments,
so two bounds on one trait that bind the name differently state nothing
(`assoc_binding_of_two_bounds_states_nothing.wado`), and an impl bound that
needs one of them is not met. Equalities that lead back to the projection being
read state nothing either
(`assoc_binding_of_mutual_bounds_states_nothing.wado`).

A value blanket does not answer a reference either (`blanket_trait_impl_applies`
mints no instance for one), so `&mut I` is an `Iterator` and not an
`IntoIterator`. A for-of loop walks such an operand as it stands, and a method
call spelling `into_iter` on it reads the referent.

- [ ] Collect a reference blanket as a match, or materialize the match from the
  winning `ImplId` (above), which makes the collection moot.

### The orphan rule still reads the AST

`coherence_errors` owns three rules and answers the duplicate impl and the
unbounded value blanket. The orphan rule still runs over the AST:

- [ ] Moving it needs each declaration's module and the package boundary, which
  `Program` does not carry yet.

### The call forms do not share one resolution yet

`Type::m(…)` asks the order which kind the type answers `m` with, and with a
receiver-taking `m` is a method call, so it shares the order. A receiver-less
`Type::m(args)` then walks the newtype chain link by link
and ranks within a link by its own rules, asking the order only among one
trait's impls. Operators and indexing filter by operand type and report
unique-or-error. A bound in a generic body takes the first bound declaring the
name. They share which impls reach the receiver, and nothing after that.

Every form binds a parameter only the trait's arguments determine, and owes its
bounds at the call (`impl_param_from_trait_arg_*.wado`). The forms reach that
through shared steps (`slot_instance_args`, `impl_instance_args`), not yet
through one resolver. Each form likewise keeps, of the impls leaving a slot to
it, those whose bounds hold there (`narrow_to_reaching`, `slot_bounds_hold`),
each from its own candidate list. An instance is keyed by every slot in slot order where the
trait reference sets one and for a value blanket, and by the target's positions
otherwise.

### Specificity is refused, and now has a named cost

Rank 3 declines to rank a blanket whose bounds imply another's, and the reason
stands: a narrower impl binding an associated type differently is the
specialization soundness question, which a rank would decide by accident.

Reflection is the first pattern to pay for it. A derivation written over the
kind traits has no last-resort arm: an `impl<T: Reflect>` meant to catch
everything else reports at every struct, beside the `impl<T: ReflectStruct>`.
So a receiver the kinds do not admit (a kind the set does not cover, or a closed
struct under a `FieldInputs` pin) produces no candidate rather than falling through, and rank
2's escape, an impl written for the receiver, cannot serve a derivation whose
subject is unknown by construction.

[Total Reflection](./wep-2026-09-05-total-reflection.md) serves that side
without a rank: one `impl<T: Reflect>` branching on the kind inside its body
leaves no overlapping pair to break. This gap is therefore independent of
reflection. Reopening it takes both of:

- [ ] Answer what a caller sees when the narrower impl binds an associated type
  differently — the question rank 3 declines.
- [ ] Answer incomparable bound sets. Supertrait closure is a partial order:
  `{Display, Reflect}` beside `{ReflectStruct, Reflect}` is neither
  narrower nor wider, so a specificity rank leaves that pair at rank 3 and
  the ambiguity report has to keep naming it.

### Two traits' associated functions of one name

Two traits declaring one associated function name for one type (a function
with no `self`) are ambiguous at `Type::f(…)`, and no spelling selects one,
since a qualified call binds `Self` from its receiver argument.

### A question past the depth bound reads as unmet

A bound whose question grows at each step never repeats one, so the solver
stops at a fixed depth of open questions and answers that the bound is not
met. Every other bound the outermost question has left to ask is unmet too,
which keeps one that grows in two directions from taking exponential time. The
report then says the type does not implement the trait, not that the question
never ends. Selection also reads that answer as a refuted candidate, so it may
pick another impl where one applies.

### `From` stops at an associated type that is a newtype

`From` holds between a newtype and each type down its chain of bases. Under
`type One<T: Src> = T::Item`, where `M` binds `Item` to `Meters` and `Meters`
is a newtype of `f64`, `One<M>` has `From<Meters>` but not `From<f64>`. `as`
reaches both.
