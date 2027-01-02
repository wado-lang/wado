# WEP: Elaborator Architecture — TypeSystem, Signatures, Annotate, Reify, Checks

## Context

The `elaborate` phase is the largest and most entangled part of the compiler.
Everything under `wado-compiler/src/elaborator/` extends one
`Elaborator<'a, H>` struct, which was the single home for type interning,
trait resolution, method dispatch, name resolution, use→def recording, and
AST → TIR construction. Adding a fact, cache, or registry had no principled
place to land; the default was "another field on `Elaborator`."

Five problems compounded as the language grew.

### The elaborator was a God Object, in data and in operations

Every concern the phase touches was bolted onto the same struct, and every
module reached into it via `impl<'a, H> Elaborator<'a, H>`. The conceptually
independent layers — the type system, the per-module annotation facts, the
AST → TIR walk — had no type-level boundary. Borrow-checker pressure pushed
shared state into `Rc<RefCell<…>>` even where shared mutability was not
conceptually required, masking the real ownership question of where a fact
lives. The per-module construction site, which rebuilt the whole struct for
each loaded module, was the canonical demonstration: no field could be added
without editing it, and none removed without touching every module reading
from `self`.

The operations were the second half of the same problem. Walker code (the
`resolve_*` recursion that writes `sem` and emits diagnostics) and query code
(method lookup, trait queries, callee-signature lookups) share one
`&mut self`. Nothing but review discipline stopped a query from mutating walk
state, or a walker arm from open-coding a query.

### `annotate` did not annotate

The elaborator ran in two calls, `annotate_modules` then
`build_tir_from_state`. The intent was that `annotate` produces a snapshot the
LSP can query and `build_tir` is the batch-only extension that emits TIR. The
implementation did not honour it: `annotate_modules` covered only
declaration-level information, and all body-level work — inference, name
resolution, dispatch, coercion choice, the desugar rewrites — happened inside
`build_tir_from_state` as a side effect of TIR emission. There was no point at
which the facts were complete, so what the LSP read was a by-product of a
batch-only artefact rather than a phase output with a contract.

### Queries re-resolved foreign declaration ASTs on demand

Roughly 40 `loaded_modules` reads outside reify each fetched a declaration's
AST to re-resolve its signature at the use site: free-function signatures,
impl headers and impl-method signatures, trait-declaration methods, effect ops
and resource statics, globals, data sections, associated-type bounds. No site
outside reify ever read a method _body_ except trait default-method synthesis.
Signatures were the whole coupling.

That re-resolution was the root of everything else. `resolve_type` is a
four-way seam — it interns through `tysys`, records use→def edges into
`sem.bindings`, reads the scope, and logs — so any query calling it needs all
of `Elaborator`, `&mut`. A suppression flag existed so a query re-resolution
would not record non-authoritative edges over the owning module's. A
perspective swap replaced ten fields so `resolve_type` could run under a
foreign module's import context.

### Reachability had no home

`elaborate` must produce reachability information: the LSP renders unused
locals, imports and items (see
[`wep-2026-05-16-unused-diagnostics.md`](./wep-2026-05-16-unused-diagnostics.md)),
and only the items reachable from world exports pass on, so what reaches
`monomorphize` / `lower` / `optimize` is what the program can run. Neither was
possible while the elaborator exposed no "annotation complete" checkpoint.

### Every check reads the sugar itself

Reify turns sugar into plain constructs. `DesugarKind` lists the forms: `assert`,
`matches`, a comparison chain, the four `for` forms, `while`, the `while let`
and `if let` chains, compound and destructuring assignment, a method call on an
indexed element, and a `From` call that collapses. A `for` over an iterator
becomes a `&mut` of its operand or a call of `into_iter`, then a `next` call each
turn.

The checks that judge what a body does never read what reify emits. They read
the AST and the facts the walk recorded:

| Check                                             | Where                    |
| ------------------------------------------------- | ------------------------ |
| Ownership modes, from which reify marks the moves | `ownership::body_modes`  |
| Affine moves and dangling references              | `affine_move_check`      |
| Effects and purity                                | `effect_check`           |
| Which outer locals a closure writes               | `CaptureWritesCollector` |

The first two now read the TIR (Roadmap).

So each check interprets every sugar on its own, and nothing reports a check
that was not taught one. When the in-place `for` changed what a loop does to
its operand, three review rounds each found another reader still holding the
old meaning. The place classification was found twice, then the capture
prepass, as a compiler crash. Last was the move check, which admitted a
dangling reference.

The checks read the AST because reify marks moves from the modes, so the modes
must exist before reify runs.

Two neighbours are not of this kind. `stale_reference` already reads TIR, after
monomorphization, since it judges each instance. `unused_variables` reads
binders and the resolution record, which are the source's own.

## Decision

`elaborate` is five components and an explicit phase order. The boundary
between the components is enforced by types, not review:

```
TypeSystem (+ Signatures)  — pipeline-wide queries; no AST, no sem writes, no logging
ModuleSemantics            — per-module facts
Elaborator                 — the per-module walker: AST in, facts out
Reify                      — facts in, TIR out; the only reader of sugar
Checks                     — TIR in, diagnostics out
```

Until
[the checks read sugar rather than TIR](#the-checks-read-sugar-rather-than-tir),
the code still differs from this design. The checks read the AST, and
`CaptureWritesCollector` decides a closure's captures.

### Phase order

```
parse → bind → load → analyze
   ↓
annotate_decls   — types → TraitEnv + Signatures → per-module decl facts
   ↓
annotate_bodies  — ×N, the walker; sole output is a populated ModuleSemantics
   ↓
liveness         — reachability over every module's recorded edges
   ↓
reify            — ×N, AST + ModuleSemantics → TirModule, every resolved body
   ↓
ownership        — the modes over TIR; marks the moves and extended temporaries
   ↓
checks           — moves, scoped writes, effects and purity, over TIR
   ↓
prune to live    — drops what liveness did not reach
   ↓
monomorphize → lower → optimize → codegen
```

The language service runs through `checks` and stops there. The batch path
runs on into the downstream pipeline. Both build TIR.

### TypeSystem — the pipeline-wide type knowledge

Holds the `TypeTable` arena, the `TraitEnv`, the builtin / WASI / world
registries, the included-files map, `Signatures`, the program's data
declarations (`DataDecls`), and the read-only caches built once during
`annotate_decls`. A walk's local declarations extend `DataDecls` in a second
table set of the same shape. It exposes the operations the rest of the compiler
asks of "the type system": interning, coercion, inference, type checking, trait
queries, method lookup. It does not know about `Module` or
`ModuleSource`-keyed per-module state.

The name is the membership rule: "would a new field belong in the type system
itself?" gates admission and prevents drift back into God-Object behaviour.

Query shape is `fn query(&self, ctx: &Scope, scope: &TypeLookup, …) -> …`, and
three rules define the boundary: `TypeSystem` never walks a body, never mutates
`ModuleSemantics`, and never logs. It reads the declaration ASTs that
`Signatures` and `TraitEnv` hold, and answers a site's `AstId` through
`Resolutions`. Queries return data — including reason chains
([`wep-2026-06-02-diagnostic-reason-chains.md`](./wep-2026-06-02-diagnostic-reason-chains.md))
— and the walker turns them into diagnostics.

### ModuleSemantics — per-module facts

One instance per loaded module, owned by `Semantics` in an
`IndexMap<ModuleSource, ModuleSemantics>`, decomposed into four sub-structs
with explicit membership rules:

- `bindings` — `use → def` edges and locally defined symbols. What the LSP
  reads for go-to-definition, find-references, and hover-on-local.
- `imports` — the per-module name resolution context derived from `use`
  declarations.
- `types` — per-`AstId` type annotations and dispatch decisions recorded
  during the body walk: the `TypeId` of every typed expression, the resolved
  target of each method call, the chosen coercion at each conversion site, the
  desugar kind for each TIR-direct rewrite.
- `decls` — module-internal declarations confirmed by elaboration, including
  the per-module digests `Signatures` is assembled from.

A trait's default body is walked once per impl, so one trait node carries a
fact set per impl. `default_method_facts` holds those beside the four, keyed by
the impl block and the default method, each a `bindings` and a `types` of its
own: the impl module's declarations and imports already answer the rest.

Each sub-struct admits a field only when "does this fit the sub-struct's
responsibility?" has a clear yes/no answer. A field that cannot be placed is a
design question, not a default into the catch-all.

Every fact map keys by bare `AstId`, which is globally unique
(`(AstIdSpace, local)`). That is what lets a fact recorded while walking
foreign AST name its node exactly, whichever module's map it lands in.

A fact has one home, the map the walk wrote it into, and every phase reads it
there. `Semantics`, keyed by bare `AstId` too, holds no second copy: it routes
a fact to the module whose walk recorded it. Routing is per fact kind, because
a node two walks reach splits its kinds across them — a callee's parameter
default is typed at each call site, while its own module records the edges
around it.

### A body fact belongs to a walk, not to a module

One module's walk is not one walk. A tuple `for-of` body is a single source
sub-tree resolved once per element, so one `AstId` inside it carries one fact
per element: a different receiver type, a different method, a different `From`
impl. `sem.types` therefore holds one `BodyFacts` per walk — the module's own,
plus the overlay each tuple `for-of` peeled off it — and a reader names the
walk it wants rather than the module.

The maps a walk records are named once, in `with_body_facts!`
(`sem/types.rs`). The `BodyFacts` struct, the lens `split_off` truncates back
to, the fact count, and reify's `ann_*` accessors are generated from that list,
so a map added to it is peeled per element and read through the overlays with
no second list to keep in step. That is the load-bearing part: the copies are
what fell out of step, silently and per fact kind, and each omission was a
miscompile of the shape "every element gets the last element's answer".

Membership: a map whose value can differ between the elements a tuple `for-of`
unrolls belongs to `BodyFacts`. `assign_places` does not — an identifier's
place is the same whichever element binds it — and neither do the
declaration-level maps (`impl_facts`, `function_effects`, `fn_param_types`, …),
since a declaration is walked once.

Reading is total over the walks at every layer. Reify consults the active
overlay stack innermost-first and then the module's own (`Reify::ann`);
`TypeAnnotations::all` answers every walk's value for one node; `Fact::all`
lifts that through `Semantics`' routing, so a check that must hold for a call
site inside an unrolled body sees each element's dispatch
(`Semantics::method_dispatches_at`) rather than one of them.
`Semantics::fact_at` keeps the singular shape and answers the first walk's.

### Signatures — every declaration signature is a decl-pass fact

Rule: after `annotate_decls`, no phase re-resolves a declaration signature
from AST. Each signature is resolved exactly once, by the decl pass, in its
own declaration frame, and stored as `TypeId`-level facts:

- Free functions — type params, param types, return type, `is_mut`,
  param-default `ast::Expr`s.
- Impl methods — per-method canonical signatures (params / return /
  `self_kind` / `is_mut` / type params / defaults), plus the owning impl's
  own facts (`ImplSig`).
- Trait-decl methods — signatures plus `Rc<ast::Function>` for default-method
  bodies (the walker's synthesis input).
- Effect ops, resource static methods (including resolved `#[cm]` names),
  global types, associated-type bounds, per-module data sections.

The canonical frame: a signature is resolved under its declaring module's
import scope, with `Self` bound to the impl target, impl and method type
params as `TypeParam` slots, and associated types as the impl's own bindings.
Use sites substitute into that frame and never re-resolve. A signature whose
meaning would depend on the use site cannot exist under this rule; if one is
found, that is a design bug to surface fail-loud, not a licence to re-resolve.

AST survives inside an entry only where the value is irreducibly AST and the
consumer is the walker or reify, never a query: param-default exprs (walked
once into their holders, per
[`wep-2026-04-11-default-arguments.md`](./wep-2026-04-11-default-arguments.md)),
associated-const value exprs, trait default-method bodies.

Placement: one struct in `elaborator/sig.rs`, next to the `DeclSig` /
`MethodSig` / `ImplSig` shapes it stores, held on `TypeSystem` behind an `Rc`
and assembled once from the per-module `ModuleDecls` digests between the decl
and body passes. Keyed by the declaring node's `AstId`, with name-keyed
indices layered on top.

Membership rule: one entry per source declaration, holding what that
declaration _says_ — its signature, or the declaration-level datum it is.
Nothing computed from a use site, and nothing a later phase recomputes.

`Signatures` deliberately does _not_ extend `TraitEnv`. The two are built in
different phases over different alphabets: `TraitEnv::build` runs before any
decl pass and indexes _names_ ("which impls exist, on what receiver, for what
trait"), then freezes behind `Arc`; signatures are `TypeId`-level and can only
exist after the decl pass has interned types. Hanging signatures off
`ImplHeader` would make `TraitEnv` a two-phase build-then-backfill structure
and cost it the immutability its consumers rely on. Two maps under the same
`(ModuleSource, AstId)` key compose just as well at the use site.

### One canonical frame implies one way to leave it

A signature's canonical frame is only enforceable if there is exactly one
operation that instantiates it. The `TypeId`-level primitive is canonical
(`TypeTable::substitute_type_params`, keyed by slot index), but nothing paired
a signature with the slots it is abstract over, so each consumer open-coded
"clone the param types, substitute each, substitute the return".

So a signature is a `DeclSig`: the slots plus the parameter and return types
resolved against them. `DeclSig::instantiate` fills the slots positionally and
is how a use site reads one; inference, which solves _for_ the arguments, is
the one consumer that reads the canonical types directly. `MethodInfo` is not
independently computed — it is exactly
`instantiate(impl_method_sig, receiver_args)`.

An impl block's own declaration facts are its `ImplSig`: its resolved
target, that target's type arguments, its trait reference's arguments, its
`type X = …` bindings, its target's fq name, and which trait declaration it
implements. All resolved in the block's frame, all read back through one
instantiation.

### A frame is abstract over its projections too, and only a use site can fill them

Slots are not the whole of what a declaration frame leaves open. A signature
written against `Self::Item` is abstract over what `Self::Item` _means_, and
that cannot be a declaration fact: `I: IntoIterator<Item = u8>` is written at
the caller. Filling the slots without it yields a projection the use site
cannot resolve — which is exactly why the trait-bound path re-resolved its
callee's AST under a doctored scope instead of instantiating.

So the substitution carries both: `SlotProjections` maps a slot to what the
projections rooted at it stand for, and
`TypeTable::substitute_type_params_with` is the one implementation, with the
slot-only `substitute_type_params` as its empty case.

The use site answers for _every_ associated type the trait declares, not only
the ones its bound names. Rebuilding the recorded projection over the
substituted base recovers its owning trait and bounds but not its bindings,
and those bindings are use-site data — `I::Iter` knowing `Item = u8` comes
from the caller. Leaving the rest to the rebuild produces a projection that
differs from the one the same name resolves to when written in source, and two
spellings of one type that do not intern together are a type error at the use
site.

A projection's own `assoc_type_bindings` are types resolved in the same frame,
so they carry its slots and are substituted with everything else — the rule
every other arm follows.

What a bound's right-hand side denotes is deliberately not resolved to fill a
gap. `Self` there names the bounded type, so answering would mean rebinding
`Self` for the duration — but a frame's `assoc_type_bindings` shadow it, so an
unrelated `impl`'s `type Item = …` answers for a type parameter's, and
recursion through the right-hand side has no fixpoint. An unanswered name
stays abstract.

### AST-shaped facts belong to `TraitEnv`, `TypeId`-level facts to `Signatures`

Both are declaration facts, and the phase that asks decides which structure
can answer. `TraitEnv::build` runs before any decl pass; `Signatures` is
assembled after all of them. So a fact the decl pass needs _about itself_ —
which trait declares `Self::X`, asked while resolving that trait's own method
signatures — can only live on `TraitEnv`, alongside `TraitDeclHeader`. Filing
it in the digest type-checks and silently answers `None`.

### One place per question

The digest only holds if each question it answers has a single implementation.
Every convergence below was forced by a defect where two of them disagreed:

- Which declaration a name means — from the module that wrote it. A name as
  written and the name a declaration calls itself differ exactly when an alias
  is in play, so a lookup keyed by the wrong one answers with another module's
  same-named type. A reference site is resolved once, by its writing module,
  and the consumers take the answer rather than each deriving one; a
  position-scoped lookup — a trait position where only trait declarations are
  candidates — is what the site answers directly, since it knows the position
  it was written in.
  [`wep-2026-08-12-declaration-identity.md`](./wep-2026-08-12-declaration-identity.md)
  owns the identity model.
- Which declarations `Type::method` can name — `qualified_method_decl_ids` for
  the declarations, `qualified_method_sig` for the signature. The spelling names
  a receiver-less method, and an instance one whose receiver the call passes as
  its first argument. One index holds both kinds, an `ImplMethodEntry` each, and
  `has_self` is the field a receiver-less lookup filters on. A lookup that stops
  at one kind answers for half the spelling, and the two halves disagree.

  A type head names the type's own method, so an inherent declaration shadows a
  trait impl's of the same name, as dot syntax already resolves it; the trait's
  is named `Trait::method`. The shadow holds within a kind. An associated
  function and a method taking a receiver are not alternatives for one call,
  because different argument lists reach them, and shadowing across the two
  would leave the associated function no spelling at all: `Trait::method()` has
  no receiver to infer `Self` from. `impl_method_entries` is the one walk that
  applies the rule, and every lookup over the spelling's declared methods is a
  projection of it.

  Which trait impl _block_ the arguments pick is a different question, and it
  keeps a walk of its own. A block that declares no method of the name still
  answers: `impl Factory for Wrap<T> {}` gives `Wrap::make()` the trait's
  default, and no method index holds that block. So the selection consults the
  resolver for the one fact the two questions share, `inherent_shadows`:
  whether the receiver's own declaration shadows the name. It asks per kind,
  because a receiver-less declaration and a receiver-taking one are reached by
  different argument lists and so shadow separately.

- How many of a callee's parameters a call's arguments cover — the call syntax,
  not the signature. Written qualified, an instance method's receiver is the
  first argument, so `CalleeParams` answers with the whole list; the method
  spelling holds the receiver separately, and there the value parameters alone
  are the answer.
- What a projection means in a frame — `frame_projection`, answering from the
  bindings a projection receiver carries and then from the enclosing bounds.
  Three implementations of this question disagreed, and the
  trait-bound path's copy is what fed the AST re-resolution.
- Which target arguments are slots — `TypeSystem::is_impl_target_param`.
- Where a method's own slots start — `MethodSig::declaring_slot_count` where a
  list is split, `declaring_slot_end` where an index is classified. `MethodInfo`
  carries the method's own slots (`method_type_param_ids`) rather than
  recounting them from receiver arguments.
- How a frame is entered — `enter_impl_frame` for a block,
  `enter_impl_method_frame` for a method within it.
- What a sugar does — reify, the one phase that reads it. See "Checks — read
  the desugared body" below.
- How a frame is left — `DeclSig::instantiate` positionally,
  `instantiate_slots` by slot index (a generic, `&`-target, blanket or
  variadic-tuple impl numbers its slots differently and a partially-concrete
  target leaves gaps), `instantiate_call` for a call site that spells the
  declaring block's arguments and the method's own separately, and
  `ImplSig::instantiate` for a block's own bindings.

### Scope — transient walk state with RAII-only mutation

One `Scope` struct (`elaborator/scope.rs`) holds the walk's transient state.
That is the trait-resolution context, the module a travelled expression
resolves in, and the stacks that stop a question from asking itself again: an
associated-type binding, a binder's bound closure, `type_implements_trait` and
the member edges it has taken. It also holds the flag that stops a speculative
walk from recording use→def edges.

Effect parameters live in `TraitContext` itself. They are declared in a
signature's `type_params` list, so they are generic-scope state, and the
`TypeParamScope` guard restores them with the rest of the context.

Guards make every change: `TypeParamScope` (with `with_type_param_args` and
`with_type_params_bound`), `with_self_binding`, `unless_on_walk` for the two
recursion sets, the `type_implements_trait` frame guard, and `util::replaced`
behind `with_resolving_home` and `with_reference_recording_suppressed`.
Enforceable by inspection: no `mem::replace` or manual clone-restore of
`Scope`'s own fields outside a guard.

The rule is about transient walk state, not about this struct. Any value saved
for a sub-walk and restored after it needs a guard. Without one, an early
return or a panic leaves it swapped. The guards are:

- `with_module_perspective_for` for the walker's module perspective, and
  `Reify::with_perspective` for Reify's.
- `util::replaced` over the recorded facts, for a walk whose facts are kept
  apart: a trait's default method walked for one impl. The walk records into a
  fresh set, the set comes back, and the enclosing one is restored.
- `Reify::with_overlay`, for the facts one element of a tuple `for-of` recorded,
  read ahead of the enclosing ones while that element is reified.
- `FunctionContext::replacing`, for a context field replaced for a sub-walk,
  such as a loop's labels. Its guard derefs to the context and restores the
  field on drop.
- `FunctionContext::enter_scope`, `enter_label` and `enter_labeled_block`, for
  a lexical block, a break target, and a labeled block with the breaks it
  collects. Each guard derefs to the context and pops its frame on drop.
- `with_caller_bindings_hidden`, while a travelled expression is walked or
  reified.

The perspective guards and `with_overlay` rest on one replace-and-restore
helper, `util::replaced`. `with_caller_bindings_hidden` nests
`FunctionContext::replacing` frames, which hand back a guard rather than taking
a closure.

### Elaborator — the walker

`Elaborator` (`elaborator.rs`) holds the `TypeSystem` handle, the one
`ModuleSemantics` the driver swaps in per module, the borrowed
compilation-unit inputs, the `Scope`, and the inference context of the body
being walked.

- No AST map on the struct. No walker arm reads an AST it does not own; the
  whole module's AST reaches the walker as the `&Module` argument its entry
  points already take. Cross-module needs are covered by `Signatures`
  (fallback-module idents, data sections, the declaring node each signature
  carries) and the `Rc`'d trait default bodies. One _declaring-side_ read
  survives: the driver fills each module's imported globals from
  `Signatures::globals` once every decl pass has run, rather than the decl
  pass re-resolving the declaring module's AST under a borrowed perspective.
- Per-call-frame data is data flow, not struct fields: `resolve_method_call_with`
  returns its dispatch outcome, and the operator's source `AstId` is a
  parameter.
- `resolve_type` stays on the walker by design. Inside the walk it is honest:
  interning, authoritative edge recording, and diagnostics are the walker's
  job. What was wrong was queries calling it.
- The suppression flag survives for one caller, and not the one it was built
  for: argument classification walks an argument _speculatively_ to choose
  among overloads, and a probe that records is a probe with a side effect.
- A closure's captures come from what the walk records, not from a prepass.
  The walk resolves every `mut` outer local a closure names through a
  reference, whatever the closure does with it. It records each write and each
  `&mut` use as it resolves one (`record_mut_ref`), sugar included. Which
  locals are boxed is decided from that record once the body is walked, and
  reify boxes what the record names.

### Reify — mechanical, and the only reader of sugar

`Reify::new` takes the `TypeSystem` and the module's `ModuleSemantics`, and
`reify_module(&Module, ModuleSource) → TirModule` walks it. The walker mirrors
the AST shape; each visit method looks up the corresponding annotation
on `ModuleSemantics.types` and emits a TIR node. No inference, no name
resolution, no dispatch decisions. Monomorphic instances created during reify
intern through `TypeSystem`.

Reify is the one phase that reads sugar, so what it emits is the whole of what
a body does. It emits every body whose walk logged no error, live or not, and
"Liveness" below says why the gate moved after the checks. Each body qualifies
on its own: an error in one function leaves the rest of its module reified. It
qualifies when its walk logged no error and typed nothing with the error type.
A declaration that failed to resolve gives its readers the error type without
a second diagnostic, and their walk records no fact below such an expression.
Reify reads a missing fact with an `.expect`, so reifying one would panic, and
on the language service's path a body beside a broken declaration is the common
case.

A module served from the snapshot is rehydrated, not reified, and copies only
what liveness reached, since no check reads it. Both prunes read one predicate,
`stdlib_snapshot::kept_by`.

Reify emits each expression attached to a declaration once, in its declaring
frame, as the walk resolved it there: a parameter default, a field default, a
`contract` clause. That copy is the one the checks read.

- Each parameter or field default is a function of its own, its holder
  (`FunctionKind::DefaultHolder`), generic over the frame's binders. It takes
  the earlier parameters the default names and, where the default may read
  one, the site's location. A trait method's are the trait's, in its frame,
  rather than one per impl. A site that omits the default calls its holder,
  and so does a derived `Default` or `Deserialize`: the field's `default_expr`
  is that call, in its struct's frame.
- A function's own `contract` clauses open its body. A trait's are in the
  holder the parser makes for them, which each impl inherits as a default
  body.

A node reify synthesizes for a sugar carries the span of the source node whose
meaning it stands for. The `&mut` and the `next` call of a `for` carry the
operand's span, and a `?`'s early return carries the `?`'s. A diagnostic then
points where an AST check points, and the `compile_error` fixtures that pin
positions hold it there.

#### A binding reify makes owns nothing

To evaluate an operand once and in the source's order, reify binds it to a
local of its own (`let $m = …`). Before affine types no binding needed an
ownership of its own, since every value was copyable. Now one does, and the
source gives none: spec-affine's owners are a parameter, a local, a temporary
and an aggregate, and a local reify mints is none of them.

The guarantee: what a sugar expands to owns, moves and drops each affine value
as the source does, so a binding reify makes owns nothing of its own. It rests
on these:

- Reify hands a binding's read on (`Move`) exactly where the position reading
  it takes the value. A binding whose read is handed on holds the value, and
  that read moves it out. A functional update's base is no operand: the
  source takes it where it binds, so its binding owns it as a `let` does. Drop elaboration asks for this answer, and guesses
  nothing from the shape of the bound value.
- Any other binding holds nothing: its value is evaluated as the position
  reading it would evaluate it. A place stays with what owns it. A temporary
  drops as a temporary does: when its statement ends, in the reverse of the
  order the temporaries began holding, or when the `let`'s scope ends where a
  `let` keeps it borrowed.
- A default naming a parameter reads the value the call supplied, before the
  call takes it: the arguments and the defaults bind ahead of the call, in call
  order, and the call moves what they bound. A `&mut xs[i]` that holds its
  element for the call reads `i` and the element in its own place in that
  order. A default is evaluated as a position of the parameter's type, so one
  naming a `&mut` reborrows it. A temporary it borrows drops as the call's
  statement ends. The move check judges it in the declaration's holder, as a
  statement of its own, and refuses in it what it refuses in a body. A
  default that moves a parameter, or leaves a `&mut` parameter a reference
  into its temporary, is refused where it is declared, a trait's with or
  without a body, since the call still passes that parameter on.
- The order each sugar evaluates its operands in is the specification's:
  arguments and defaults (spec-functions), a comparison chain, a destructuring
  assignment (spec-expressions), a literal's fields and spread (spec-types,
  spec-literals), a template's holes (spec-literals), and an index swap
  (spec-standard-traits).

Reify marks each binding it makes of an operand (`ExprMarks::operand`), so
drop elaboration tells it from a binding the source wrote. A mutable binding
reify makes (`bind_mut`: a loop's index, or the element an indexed compound
assignment holds until it stores it back) is no operand and carries no mark.

Reify reads no ownership mode. `assert` is the one sugar whose expansion
depends on one: it binds an affine operand unless the condition takes it. Reify
asks the ownership walk over the operand's TIR, which it has already emitted.
The positions above an operand decide its mode, and a condition is read whole,
so the sub-tree answers on its own.

Completeness rule — the contract that makes reify mechanical: every fact reify
needs to emit a node is recorded by `annotate`, keyed by `AstId`. Reify
re-derives only what is _uniquely determined by the AST alone_ — literal
kinds, the syntactic shape of a node (`Index` vs `Field`) — never anything
scope-, inference-, dispatch-, or mangling-sensitive.

Three boundary invariants keep it that way:

- Fail-loud, not fail-safe. Reify does not fall back to recomputation when a
  fact is absent; every decision-bearing read is an `.expect`. Exactly one
  type resolution survives, `resolve_global_type`: the global read for a
  snapshot-rehydrated callee module, whose `ModuleSemantics` legitimately
  carries no `current_module_globals` — a documented exception, not a
  fallback.
- Every body fact is read through its `ann_*` accessor, so the walk reify is
  replaying is the walk it reads. A direct `sem.types` read of a `BodyFacts`
  map sees the module's own walk with each tuple `for-of` element's entries
  already peeled out of it — not a stale answer but a missing one.
- Single source for the projection rule. The "dense, real type params"
  predicate (`!effect`) that fixes positional monomorph slots
  lives once, as `ast::GenericParam::is_real_type_param`, and the sites that
  filter call it rather than re-spell it.

### Checks — read the desugared body

Every check that judges what a body does reads the TIR reify emits: the
ownership modes, the move check, the scoped-place check, and the effect and
purity checks. A TIR call names its callee's `DefId`, so a check reads the
callee's effects and signature from `Signatures` and resolves nothing.

A check reads the AST only for what the source alone says: a name, a span, a
lint attribute. It never matches a sugar node (`Stmt::ForOf`, a `?`, a
`let … else`) to decide what a body does. A sugar added later is reified once,
and every check sees it.

What each check sees follows from what reify emits:

- A generic function is checked once, as its template, the level the AST
  checks read. `stale_reference` stays on the monomorphized instances, since
  what it judges depends on the type argument.
- A tuple `for-of` is unrolled per element, so a check sees each element's
  types and dispatch rather than the first walk's.
- A trait's default body is reified once more in the trait's own frame, with
  `Self` the trait's, and checked there, so a trait no impl implements is
  checked too. An `affine trait`'s default body treats `Self` as affine there
  (`spec-affine.md`). The per-impl replays are checked only by
  `stale_reference`, which judges each instance. Nothing calls the trait's
  copy, and the prune after the checks drops it, a snapshot's too, as it drops
  a defaults holder.
- A position reify emits more than once, such as a tuple `for-of`'s
  per-element copies, reports a diagnostic once per position and message.
- The ownership pass computes the modes over TIR and marks the moves and the
  extended temporaries on the nodes. The move check and drop elaboration read
  the same marks, so the static rule and the drops agree.

A body whose walk logged an error gets no TIR, and so none of these checks. Its
errors are what the user fixes first, and a check over a body with holes
reports what the holes caused. rustc skips borrow checking such a body for the
same reason. The batch compiler already stops before the checks on any error.
The language service does not: it runs them over whatever facts a broken body
left, and after this it reports them once the body resolves.

The language service builds TIR on every edit. Against the body walk it already
runs, reify costs less than the checks do:

| Program                           | Reify / body walk | Checks / body walk |
| --------------------------------- | ----------------- | ------------------ |
| `package-gale/src/main.wado`      | 0.12              | 0.41               |
| `package-firebrand/src/main.wado` | 0.42              | 0.84               |

Measured with `wado compile --log-level debug -O0 <entry>`, summing the
`elaborate/annotate_bodies`, `elaborate/reify` and `effect-check` spans with
`.claude/skills/profiling-wado-compiler/scripts/analyze_spans.ts`. The language
service runs the same spans: reify emits every clean body, dead or live, and
the span covers rehydrating the snapshot's modules on both paths.

#### TIR keeps every reference layer

Reify emits every reference layer a body has as a node of its own. That covers
each `&` and `&mut` the source writes, the auto-ref a `&self` receiver takes,
the auto-deref of a field read or a receiver through a reference, and the
reborrow `&*r`. A place is a root (a local, a capture, a global) and a list of
projections: a field, a dereference, an element.

Folding `*&e` to `e` keeps what a body evaluates to, but not what it owns. The
two below compute the same value. The first reads through a borrow, and a
borrow lends nothing to move out of. The second moves out of `h`.

```wado
let a = (&h).r;
let b = h.r;
```

A judgment of what a body owns therefore needs every layer. That covers the
ownership modes, the move check and drop elaboration. Folding the layers is an
optimization of the evaluation, so it runs after the last such judgment.

Each pass asks one place resolver about a place: its root, its projections,
and whether it goes through a reference. A pass does not match the node shapes
itself. A pass that matches shapes holds a partial answer, and a new layer
breaks it where no test looks.

This is the shape MIR gives Rust. rustc checks borrows on MIR with every borrow
and dereference explicit, and folds `&*` only in the optimizations after that.

### Liveness

`liveness` computes source-level reachability between `annotate_bodies` and
`reify`. Its policy surface — roots, stdlib exclusion, suppression, severity —
is owned by
[`wep-2026-05-16-unused-diagnostics.md`](./wep-2026-05-16-unused-diagnostics.md).
This WEP owns the mechanism: the data it produces, the graph it walks, and the
contract the prune after the checks holds against it.

`Liveness` is a non-optional field on `Semantics`, computed immediately after
every `ModuleSemantics` is populated and before reify. It carries the items
reachable from production roots ∪ tests (the gate), the candidates reachable
from neither, and the candidates reachable from tests but not production. The
diagnostic emitter and the prune read the same reachability result;
`CompilerOptions::unused_diagnostics` gates only whether the dead set is
emitted as warnings, never the gate.

Nodes are the top-level code items of every loaded module — free functions,
impl methods, trait methods including default bodies, and globals — each keyed
by its defining `AstId`. Stdlib items are nodes too, since user code reaches
them, but only user-authored nodes are eligible for the dead set.
An item's edges are read off its bodies when a closure first reaches it, so a
use inside a closure belongs to the enclosing top-level item. What an item reads
is kept beside its module's facts (`item_reads::ReadCache`), so the compiles a
snapshot serves work out a stdlib item once.

Each recorded use-site becomes an edge `enclosing-item(use) → target`, from
two sources: `bindings.references`, whose def-side is a node (free-function
calls, global reads, variant-case construction, and the method a spelled call
dispatched to), and the dispatch facts in `types` for the sites that spell no
name at all — an overloaded operator, a subscript read or write, a `From`
conversion, a `for-of` iterator, a literal coercing through `From<Array<…>>`,
a template hole, whose specifier selects the format trait, and a handler
binding, whose target is the whole `impl` block the dispatch
wrapper may route any of the effect's operations to. Each such fact carries the
`DefId` dispatch selected, recorded at the same moment as the decision, so the
edge names a declaration rather than re-deriving one from a mangled name.
The closures behind the unused diagnostics are a BFS over these edges. The
emitted one also asks which types the reached code holds, as "Impls wait for
their type" below says.

Fail-loud, not fail-safe: a dispatch fact that cannot be resolved to a
defining `AstId` is a graph bug, not an over-approximation site. If the graph
drops a live item, the missing symbol surfaces as an ICE downstream — never as
silently miscompiled output — and the fix is the missing edge kind. The dual
failure, an item that is unused but not reported, is what this design
optimises against.

A declared method carrying a default body is a node like any other, not a root.
The call that lands on it records a dispatch fact, so the body rides that edge.
A program reaching neither the method nor an impl of its trait therefore needs
none of what the body calls. That is what keeps `core:prelude`'s parse and
format closures out of a program that parses and formats nothing.

A `pub` item is a root of the production closure, which decides what is reported
dead: it is the package's external surface. An offered trait's default body is
part of it, since an impl beyond the package may inherit the body. Neither is a
root of the emitted closure, which takes both only on a call. That closure's own
roots are the modules the compile judges whole, every `export fn`, the globals
of user code, whose initializer may trap, and what the compiler names itself. A
stdlib global is emitted when a reached body reads it.

Two kinds of declared method have no fact to ride, and each is a root:

- an operation of an `interface` or a `resource`, whose dispatch wrapper
  `synthesis::effect_dispatch` mints after this pass;
- a method with a parameter default, which reify materializes at every call
  that omits the argument.

#### Impls wait for their type

Monomorphization picks an impl by the type a call lands on, and picks it only
for a type the program holds. So in the emitted closure, an edge to a method of
an impl written for a type waits until a reached item holds that type.
`held_types::HeldTypes` collects them. A type is held where a reached signature
or body records it, and so is every type it is built over: its arguments, its
fields and payloads, a newtype's base, and what its impls bind an associated type
to, once a held type projects that associated type. An impl whose target any
type may match, a blanket or one for a reference, a tuple or a function, does not
wait. The closures behind the diagnostics do not wait either.

A derived impl waits as a written one does. Every derive reads its module through
`synthesis::held_module::HeldModule`, which shows it only the declarations this
set holds. So each type the program uses is made before this pass, the type of a
template literal included: annotate makes it once the body has settled its holes.

A type is told by its head alone, so `impl Tag for Box<i32>` waits for any
`Box`.

Four paths are undecidable at the source level, and each gets a stated rule.
Each edge below waits as above.

A trait method reached through a generic type parameter
(`fn show<T: Display>(x: T) { x.fmt() }`, `C::from_iter(self)`, or a projection
like `S::MapSerializer`): `annotate` records the edge to the trait method, and
the concrete impl is selected during monomorphization, which the source graph
does not run. So reaching a trait method reaches the corresponding method on
every impl of that trait. It is also what carries the faces a derive expands
into: the synthesised body is TIR this graph never sees, but the impls it calls
are reached through the bound like any other, from a `T: Serialize` entry point
down through `Serializer::begin_seq`.

A generic impl block standing beside one written for a single instantiation of
the same head (`impl<T> Tag for Box<T>` and `impl Tag for Box<i32>`):
coherence Rule 1 gives the specific block, and monomorphization settles it by
mangled-name collision. The source spells only the call through the template,
so the template's method gets an edge to the specific block's same-named
method — an edge, not a root: a program that never reaches the template needs
neither block.

A blanket over a bare type parameter (`impl<T: Shout> Show for T`) covers
every head, so its method gets the edge to the same-named method of every other
block of its trait. A call through the blanket's bound
(`fn f<T: Shout>(x: T) { x.show() }`) reaches the blanket alone, yet lands on
the receiver's own block.

A trait whose calls a synthesis pass mints after this one runs: `Inspect`, which
a derived body and an assertion's message call, and the reflection faces
`reflect_bridge` mints per monomorphized type. No fact names either, so the
methods of a block implementing one are roots. Membership is
`CompilerItem::dispatched_by_synthesis`, so the registry states the rule once
and a trait added later cannot be forgotten.

An inherent method or a free function a later phase calls by its `CompilerItem`
is a root too. A method waits for the type it is declared on, and a function that
lowers a primitive's casts for that primitive (`CompilerItem::casts_primitive`).

Gating is sound only where no check reads what the gate drops. A semantic
diagnostic can fire on dead code (effect, stores, purity, world-export
conformance), so the gate sits after the checks: reify emits every resolved
body, the checks read them all, and the prune drops what liveness did not
reach. When the checks ran on `TirModule`s behind a gate on reify, dropping a
dead function silently suppressed its error.

`optimize/dce.rs` stays in place for the post-monomorphization population:
monomorph clones, synthesised CM bindings and effect-dispatch helpers, which
never pass through `Semantics`. It retires only from diagnostic emission.

### The prune before `lower`

`liveness` answers source-level reachability. `prelower_reach` asks the same
question again over the monomorphized TIR, which holds a different population.
It walks from the roots and drops every function no root reaches, so `lower`
never translates it and `optimize` never walks it.

It drops them in two steps, because `lower::check` reads bodies too. The prune
before that check also roots every function of a module the compile judges
whole, reached or not, so the check still reports on them. The one after it
drops those.

On the Gale generator at `-O1`, timed against the same compile with `prune`
skipped (three runs each):

| Functions after monomorphization | Pruned | `lower`, pruned / unpruned | `optimize`, pruned / unpruned |
| -------------------------------: | -----: | -------------------------: | ----------------------------: |
|                            24566 |  11628 |                       0.88 |                          0.95 |

```sh
wado compile -O1 --world core:kiln/generator \
  --compiler-trace prelower_reach --log-level debug package-gale/src/generator.wado -o scratchpad/gale.wasm
```

The trace gives the counts and the `lower` and `optimize` spans the times. No
switch skips `prune`: the unpruned arm is the same command on a build whose
`prelower_reach::before_check` and `before_lower` leave out their `prune` calls.

A root is a CM export, a `.wasm` asset's export, a compiler item, a per-type
bridge, a global initializer, or the `Eq` or `Ord` impl of `String`, `i128` or
`u128`. `lower` calls those impls from a node that names no callee: a string
literal pattern, a wide-int comparison. A pattern on any other type names its
comparison in TIR.

A `builtin::variant_tag` marker names no callee either, since which reader it
calls depends on the boxing `lower` plans. The walk keeps every reader of a
type's tag, its `ReflectVariant` impls and its `$variant_tag$` bridges, once a
reached body holds a marker on that type. A type is told by its head, so one
instance's marker keeps the bridges of all of them.

Every other call `lower` writes is spelled through a `CompilerItem`, which is a
root already.

An impl is matched by the declaration identity of its trait and of its receiver,
not by the spelling of either.

The root set has to be this narrow to be worth anything. Rooting every impl of
every compiler-item trait prunes a small fraction of what this root set does,
because `Inspect` alone is derived for every type and reaches most functions.
Rooting the `Eq` and `Ord` impls and the tag readers of every type costs less,
yet doubles what `lower` translates for a program of one `assert`.

Enumerating the minters is not a fix for the class, since the next one added
breaks it again. The net goes in `Interner::resolve`, where every minted call
lands: it asserts there, in every build, that it never stubs a name the prune
dropped, and the panic names the callee. A new minter then fails in CI on the
first fixture that exercises it, rather than surfacing as an unresolved call at
WIR build.

The two checks answer different questions and both are needed.
`--compiler-trace prelower_reach` reports per compile how much of the TIR the walk
reached, which is how to size a root set. Comparing the output bytes of every
fixture compiled both ways is the correctness check: no fixture may differ, or
fail in one arm alone. Some fixtures fail to compile under `--world test` either
way, so compare the arms rather than count failures. Some differences are not
defects, since the code each function holds is the same:

- `lower` numbers `$Closure_N` and orders the `$value_copy$` helpers as it meets
  them, so a smaller population renumbers the one and reorders the other.
- At `-O0`, a function or a type only a pruned function names is gone from the
  output.
- At `-O0`, one unused type can appear. Every instance of a bodiless builtin such
  as `array_clone` shares one declaration, which keeps alive the type arguments
  of the first instance `lower` meets.

### Naming

`elaborate` survives as the umbrella term and physical directory name;
`wado-compiler/src/elaborator/` hosts the layers as submodules. The phase
names exposed in pipeline diagrams and entry points are `annotate` and
`reify`. This matches the established use of "elaboration" in PL theory (Coq,
Lean, Idris) for the same kind of work.

### Rejected alternatives

Passing a narrow "resolution context" — type table, reference sink, logger,
scope — into the query layer, keeping on-demand foreign-signature resolution.
Rejected: it re-creates the God Object as a parameter bundle. The suppression
gate, the perspective swaps, and the per-use-site re-resolution all stay — it
treats the symptom, and the query layer still cannot be tested without a
walker. The digest removes the cause.

Recording what a sugar does to its operands as one more fact, such as "this
operand is lent a `&mut`", and teaching every check to read it. Rejected: it
answers the operand question for `for` alone. The next sugar a check must
understand, such as a `?`'s conversion or a handler's dispatch, needs another
fact and another round of teaching. TIR is that fact for every sugar at once.

### Module layout

```
wado-compiler/src/elaborator.rs    # umbrella
wado-compiler/src/elaborator/
├── tysys.rs       # TypeSystem and its operations
├── sig.rs         # Signatures, DeclSig / MethodSig / ImplSig
├── scope.rs       # Scope and its RAII guards
├── sem.rs         # ModuleSemantics (re-exports its sub-structs)
├── sem/{bindings,imports,types,decls}.rs
├── liveness.rs    # cross-module reachability
└── reify.rs       # AST + ModuleSemantics → TirModule
```

The four sub-structs of `ModuleSemantics` each get their own file because
their membership rule is file-scoped. The crate uses the no-`mod.rs`
convention.

`sem/types.rs` opens with `with_body_facts!`, the list every per-walk map is
declared in. It is exported, and reify invokes it with its own accessor macro,
so the two files cannot hold different lists: a map is added in one place and
the accessor appears.

### Reading the digest

A consumer reads it via `.expect(…)` — a missing entry is a loud panic, never
a fallback to AST re-resolution. That needs no separate completeness test: the
body walk visits every impl block in every module and `.expect`s the entry, so
the suite fails deterministically at the declaration rather than at whichever
use site reaches it first.

### How the trait-bound path reads the digest

A method reached through a generic bound instantiates the recorded
`MethodSig`, in three parts:

- The trait method's `DeclSig`, with `Self` as slot 0 and the method's own
  parameters after it. The decl pass records it in exactly that frame, so the
  receiver fills slot 0 and nothing else is needed from the declaration.
- What the trait's associated types mean at this use site — from the caller's
  bound (`I: IntoIterator<Item = u8>` answers `I::Item`) or from a
  projection receiver's own bindings. Use-site data, so it enters as
  `SlotProjections`, never as a re-resolution.
- The `ast::TraitBound` lists behind both. Declaration facts, but AST-shaped,
  so they stay on `TraitEnv` as `TraitDeclHeader::assoc_types`.

The query writes no walk state: no scope to enter, no `self_type` to set, no
`assoc_type_bindings` to seed and restore.

### What the dispatch path reads instead of an impl block's AST

Every question `lookup_method_info` asked of the AST is the declaring block's
own `ImplSig` entry, instantiated through the slot map the candidate's shape
implies (`instantiate_slots`, since a blanket, `&`-target or variadic-tuple
block binds its slots from the receiver in a way the target arguments alone do
not say):

- its `type X = …` bindings and its trait reference's arguments — resolved
  once in the block's frame, so a binding naming a type private to the
  declaring module means what the block wrote;
- `Self` — the block's own resolved target, which is also what a concrete
  candidate is matched against;
- the target's fq name and which trait declaration the block implements —
  name-level, but _frame_-level too, so the decl pass is the only phase that
  can answer them without borrowing another module's imports.

Nothing about the answer is call-site-shaped except the slot map, so the query
neither swaps a perspective nor suppresses a recording.

### Invariants, enforceable by inspection

Each is a grep:

| Rule                                             | Target | Now |
| ------------------------------------------------ | ------ | --- |
| Hand-kept copies of the body-fact list           | 0      | 0   |
| Body-fact reads in reify outside `ann_*`         | 0      | 1   |
| AST-map reads outside reify / decl pass          | 0      | 0   |
| Whole-module AST scans outside the decl pass     | 0      | 0   |
| Reify `resolve_global_type` call sites           | 1      | 1   |
| Reify `loaded_modules` / `symbols` reads         | 0      | 7   |
| Reify `type_lookup()` call sites                 | 0      | 12  |
| `TypeLookup { … }` literals                      | 1      | 3   |
| `TirTypeParam { … }` literals                    | 1      | 3   |
| `is_real_type_param` re-spelled inline           | 0      | 2   |
| Name-keyed AST predicates                        | 0      | 1   |
| AST-level type-param substitution helpers        | 0      | 0   |
| Walk state swapped and restored outside a guard  | 0      | 0   |
| Scope, label or overlay frames popped by hand    | 0      | 0   |
| `with_module_perspective_for` call sites         | 2      | 2   |
| `with_reference_recording_suppressed` call sites | 1      | 1   |
| Walker signatures taking or returning a TIR node | 0      | 0   |
| Checks that match a sugar node                   | 0      | 5   |

The perspective and suppression rows are floors, not zeroes, and each is a
walker frame rather than a query. One perspective swap is the retry a travelled
expression gets when it spells a generic type only its own module imports
([`wep-2026-04-11-default-arguments.md`](./wep-2026-04-11-default-arguments.md)).
The other is `in_trait_frame`, which reads a trait where it is written,
whoever asks. The surviving suppression is the argument-classification probe.
Every row whose count exceeds its target is on the [roadmap](#roadmap).

### Trade-offs

- Batch compilation walks each body twice: `annotate_bodies` for the facts,
  `reify` for the emission. Merging the two back into one walk is not on the
  table — the phase boundary is the load-bearing decision.
- The language service reifies every resolved body on every edit, which the
  measurement under "Checks — read the desugared body" sizes.
- A body with a walk error reports none of the checks until it resolves.
- Every declaration's signature is resolved whether or not a use site names it,
  so a declaration nothing reaches must still be resolvable in its own frame.
- Digests hold AST fragments (default exprs, associated-const values, trait
  default bodies), so for those nodes the AST outlives the walk that read it.
- Diagnostic timing shifts: a broken signature errors once at its declaration,
  not at each use.
- A body fact is read per walk, so a consumer wanting one answer for a node
  must say which walk it means. `Semantics::fact_at` answering the first is a
  default, not a derivation, and a check that must hold for every element says
  so.
- `TypeAnnotations` derefs to its own `BodyFacts`, so a recorder writes
  `types.<map>` whichever group holds the map. The two groups are then
  distinguishable only at the struct definition.
- Bigger up-front design surface. The membership rules must be respected when
  adding fields — which is the point, since they replace the absence of any
  rule.

### Risks and mitigations

- A signature whose meaning secretly depends on use-site context (e.g.
  caller-side associated-type bindings). Surfaces as an `.expect` panic or a
  golden diff; the fix is to widen the canonical frame or add an explicit
  substitution input — never use-site re-resolution.
- `ModuleSemantics` or `Signatures` becomes the new dumping ground. Both
  membership rules are one sentence; reviews reject anything that is not a
  declaration's signature, or that has no sub-struct.
- A body fact filed outside `with_body_facts!` because the placement question
  was skipped. It compiles, and it is wrong only for a node inside an unrolled
  tuple `for-of` — the corner the corpus covers thinnest.
  `tuple_for_of_element_facts.wado` and `tuple_for_of_effect_error.wado` are
  the two fixtures a new fact is exercised against.
- Stdlib-snapshot compatibility: `Signatures` is built in the same pass and
  seeded the same way as the other decl tables; the snapshot round-trip tests
  cover it.

## Roadmap

Each item below is a measurement over the tree, and each says what finishing it
means. An item that waits on another says so. Three rules are what they are
measured against.

- One list. A set the compiler must keep in step is written once and everything
  else generated from it; a field-by-field copy is a defect that has not fired
  yet.
- One answerer. A question asked in several places gets one implementation, and
  the partial ones are deleted rather than wrapped.
- One home. A fact is recorded where it is decided and read where it is
  recorded; a phase recomputing a fact it could have read is re-deciding.

### The checks read sugar rather than TIR

The five readers in "Every check reads the sugar itself" each interpret the
sugar on their own. Each step below lands on its own pull request, and the
`compile_error` fixtures pass unchanged after each, positions included. Each
step also keeps these:

- "One answerer" holds when a step lands, not only at the end. A step that
  moves a judgment moves its readers with it and deletes the old one. A
  check that reads a TIR answer back onto the AST is the same judgment twice,
  since TIR carries no `AstId` to say which expression a node stands for: the
  check walks TIR itself.
- A step first writes the guarantee it keeps and the conditions it rests on,
  here, and is reviewed against that list. What the work shows wrong in that
  list, or in this plan, is corrected here as the step goes.
- A step that ports a check gives each node reify synthesizes for a sugar, and
  the check reads, the span of the source node it stands for. Which span that
  is follows from where the AST check reports, so the `compile_error` fixtures
  are what verify it, and no step sets spans ahead of the check that reads
  them.
- A step changes no rule of the language beyond fixing a bug. A plain bug, where
  the compiler breaks a rule the specification states, is fixed in the step. A
  fix that is not plain, such as one that picks between readings of a rule,
  stops the step until the human decides.

The steps, in order:

- [x] Reify on the language service's path too, and delete `build_tir`.
- [x] Reify every clean body, live or not, and move the liveness gate to a
  prune after the checks.
- [x] Skip from reify only a body whose walk logged an error, not its module,
  and keep the TIR an incomplete analysis reified.
- [x] Fault only the body a syntax error or a misplaced `vouched` stands in,
  and let a `#[wire(tag)]` fault, which reify never reads, fault none. A trait
  default body's fault reaches every impl that inherits it, and a module whose
  reify copies a default or an associated constant's value from a module reify
  leaves out is left out too.
- [x] Let a declaration that failed to resolve fault only the bodies whose walk
  typed something with its error type, in any module.
- [x] Emit each parameter default, field default and `contract` clause once in
  its declaring frame.
- [x] Reify each trait default body in the trait's frame, so every body an AST
  check reads has TIR. The guarantee rests on these:
  - The AST checks read a free function, an impl method, a trait method with a
    body, an interface or resource operation's default, a test, and the
    parameter defaults of each. Reify emitted all but the trait method's body
    in a frame of its own; the trait's frame is the one added.
  - The walk with `Self` abstract records, under the method's own `AstId`,
    every fact `reify_callable` reads: the parameter and return types, the
    effects, the type parameters and the declared attributes. The attributes
    are checked there, outside the body, so an attribute error faults no body.
  - A body that walk faulted is skipped, as every faulted body is.
  - The copy is `FunctionKind::TraitDefault`. `kept_by` drops it in both
    prunes, and `lower` refuses one that reaches it.
  - The copy emits nothing else the module keeps. Its walk kept no local item,
    since every declaration it made was against the abstract `Self`; each
    impl that inherits the body declares and emits its own. Reify reifies the
    copies after every other body of the module, so a template type a lowered
    body uses is minted by that body, and one only a copy mints is not emitted.
- [x] Give a binding reify makes no ownership of its own, as "A binding reify
  makes owns nothing" lists. A comparison chain over affine places crashed the
  compiler, one over temporaries dropped them out of order, a default reading
  an affine parameter read it after the call moved it, a default moving one
  went unrefused, and a binding of a closure's capture dropped it twice. The
  AST check judged the source, so nothing compared it with what reify emitted.
- [x] Compute the ownership modes over TIR, after reify, mark the moves and
  extended temporaries there, and port the affine move check to read them.
  `assert` asks the operand's TIR. The step deletes both AST ownership walks,
  `ownership::body_modes` and `ownership::expr_modes`, the
  `ownership::BodyFacts` reader they share, and the move check's AST walk. It
  first writes down what a place is (a local, a field path, a cast, a
  dereference, a borrow) and the order each sugar evaluates its operands in.
  It is the first to read a trait's copy, which declares only the method's own
  type parameters, not the trait's or its `Self`, and shares its `DefId` with
  each impl's replay. The step settles both before the check reads it. The
  guarantee: what a body moves, and which temporaries a `let` keeps, is
  decided once, over the TIR reify emits, and drop elaboration, the move check
  and `assert` read those marks and decide nothing of their own. It rests on
  these:
  - A place is a local, a closure's capture, a global, or a field path into
    one, a tuple's constant subscript being its field. Nothing else is: a
    dereference and an element read storage another owner keeps, a cast and a
    spread move where their result moves, and a call's result or a literal is
    a temporary.
  - A position takes its operand where the value lands in an owner: a `let`,
    a by-value argument or receiver, a literal's field or element, a spread
    base, a `return`, a `?`'s operand, a scrutinee, a `for`'s iterable, and a
    block's value or a `break`'s where the block stands in such a position.
    Any other position borrows: an operator's operand, a condition, a C-style
    `for`'s update, a guard, a
    subscript, a template hole, a `matches` operand, and the operand of a `&`
    or a `&mut`, even where reify reads through the reference and leaves it
    out.
  - A taking position reborrows a `&mut` rather than taking it, so the
    original stays usable, except where no type is stated: a `let` that binds
    one name and states none, an expression statement, a `task return`, a
    destructuring assignment's value, a `?`'s operand, a spread base, a
    handler, a tuple `for`'s element, a tuple comprehension's operand and
    body, a closure's body, and a global's initializer. A `for` that walks its
    iterable in place borrows it.
  - A field read takes the aggregate only where it takes an affine field; any
    other field read copies the field out and borrows the aggregate.
  - A binding reify makes of an operand is taken as its reads take it: where
    any read takes it, and borrowed where every read borrows. Its value is
    decided after its reads, the last binding first, as a later operand may
    read an earlier one.
  - A `let` keeps borrowed the operand of a borrow in its initializer, reached
    through a literal's elements, a cast and a widening, and what a field read or a
    dereference of such an operand reads from. Each of those that is no place
    is a temporary that drops as the `let`'s scope ends.
  - A parameter default is a position of the parameter's type, and no `let`
    keeps what it borrows.
  - The move check's part of it rests on these too:
    - A take is a `Move`, and nothing else is. A taken read of an affine
      value through a reference or out of a container is wrapped in one as
      well, though it names no place the body owns, so the check refuses it
      without deciding its position again.
    - The check follows the paths the TIR spells: blocks, branches, loops,
      labeled blocks and jumps. A loop reify built from a `for` is one like
      any other.
    - Each declaration is judged once: a function's body, a test's, its
      defaults in their holders, and a trait's default body in the trait's
      copy. An impl's replay of that body and an `unchecked` twin are copies
      of one of those, and the check skips them.
    - A report points where the AST check it replaced pointed: a move and a
      read at the place's root, a pattern at the pattern.
    - What reify adds to a body is no use of its own. A value a failing
      `assert` quotes in its report is no read (`ExprMarks::reported`). A
      subscript store `c[i] = v` and a swap `[c[i], c[j]] = [c[j], c[i]]`,
      which reify spells as `index_assign` and `index_swap` calls
      (`ExprMarks::element_store`), are a `&mut` use of the container only
      where they drop an element, which a swap never does. A binding reify
      makes of an operand is that operand's place, and handing on a `&mut` it
      reborrowed takes the reborrow, not the operand. The `&mut` a closure's
      mutable capture holds is the binding it captures.
    - A `&mut` use of a binding writes through only to what a value that can
      hold a `&mut` holds.
    - A borrow a call's parameter cannot keep counts only what its referent
      holds, whether the source wrote `&place` or a call returned the
      reference, as `&c[i]`'s `index_ref` does.
    - A field of a tuple an immutable `let` bound as it was built holds what
      that element refers into, as it has since the binding.
- [ ] Port the scoped-place check to TIR.
- [ ] Port the effect and purity checks to TIR.
- [ ] Decide closure captures over TIR, and delete `CaptureWritesCollector`
  and the walk's `record_mut_ref`.
- [ ] Delete what read a loop as sugar: the `Stmt::ForOf` arms of the checks.

Finishing it: the "Checks that match a sugar node" row reads 0.

### Reference layers fold after the marks

Reify emits every layer: a receiver's `*&e`, a field read through a reference
and a reborrow `&*r` each keep their `Deref`, and the ownership marks read
them. Two folds follow the marks:

- The marks fold a reborrow `&*r` the source wrote into `r` where the two
  have the same type. Lowering takes a `&mut *p` it meets for a fresh box of
  `*p`, which a write through it is stored back from, so it must not meet the
  source's.
- Lowering folds a field's `Deref` into the handle it reads through, and keeps
  `*&e`: a write through `*&mut x` reaches the box of a boxed `x`, where
  `x = v` would not.

Each question about a place walks the node shapes itself, reify's own included.
A layer added to the tree changes what each walk answers, one walk at a time.
Emitting the layers first and patching each walk to see past them adds a
second answer beside every first one. So the walks became one first, while the
tree was still the one they read.

The walks that take a place apart by its syntax:

| Walk                                                       | Roots it accepts                | Steps it passes                                       | What it answers                         |
| ---------------------------------------------------------- | ------------------------------- | ----------------------------------------------------- | --------------------------------------- |
| `tir_ownership::is_place`                                  | local, capture, global          | field                                                 | whether a move can empty it             |
| `affine_drop::is_place`                                    | local carrying an affine value  | field                                                 | whether a move can empty it             |
| `affine_drop::reference_under_place`                       | a node of a reference type      | field, deref                                          | the reference a field chain starts from |
| `func_inst::is_pure_place`                                 | local                           | field, ref, mut ref, deref                            | whether evaluating it is unobservable   |
| `reify::scoped_temp`                                       | local                           | ref, mut ref, deref                                   | the local an argument names             |
| `reify::place_base_mut`                                    | anything                        | field, index, deref                                   | the base to bind ahead of a call        |
| `reify::is_place_hole`                                     | local, global                   | field, index                                          | whether a template hole reads in situ   |
| `place::is_place`, `is_source_place`                       | local; global and accessor call | field, payload, index, cast, ref, mut ref, deref      | whether it is a place                   |
| `place::source_place_subscripts_mut`                       | as `is_source_place`            | as `is_source_place`                                  | the subscripts along it                 |
| `place::place_root`                                        | local                           | as `is_place`, stopping at a deref                    | the root local                          |
| `place::field_chain`                                       | local                           | field, cast                                           | the fields from the root                |
| `place::unwrap_ref`, `receiver_place`                      | anything                        | one ref or mut ref, `receiver_place` not over a deref | the borrowed place                      |
| `place::PlaceKind::of`                                     | local, deref                    | none                                                  | storage, field or value                 |
| `last_use::alias_root`, `whole_value_writes::target_local` | local                           | every step                                            | the root local                          |
| `last_use::clean_root`                                     | local                           | field                                                 | the root of a field chain               |
| `last_use::referenced_place`                               | a ref or mut ref                | field, payload, index, cast, deref                    | the borrow a chain bottoms out in       |
| `observed::referenced_place`                               | a ref or mut ref                | none                                                  | the place a borrow takes                |
| `last_use::rebinds_place`                                  | a deref of a cell               | none                                                  | whether a write rebinds its place       |
| `retention::place_root`                                    | local                           | field, payload, index, cast, any unary                | the root local and its type             |
| `mut_ref_writeback::place_root`                            | local, capture                  | field, index, deref                                   | the root slot                           |
| `whole_value_writes::root_of`                              | local, capture                  | `&mut *r`                                             | the root slot                           |
| `lean::place_path`                                         | local                           | field, cast, any unary                                | the root and the field names            |
| `observed::field_steps`                                    | anything                        | every step                                            | the fields along it                     |
| `observed::mark_inner_refs`                                | anything                        | every step                                            | the borrows along it                    |
| `func_inst::expr_projects_local`                           | local, a struct literal         | every step but a payload                              | whether it projects a given local       |

These walk the same steps while they do work at each one, so they keep their
own walk and step through the one decomposition instead:
`place::Resolver::names`, `points_to`'s and `flow`'s `place` and `eval_kind`,
`flow::storage_of`, `last_use::walk_place_base` and `ref_read`,
`analyze::source_root`, `confine::taint_of`, `ownership::projected` and
`is_receiver_projection`, `retention::carried`, `whole_value_writes::carried`,
and `pattern::place_is_writable`.

Other walks still match a reference node themselves, outside the table: a
`TirUnaryOp::Ref | TirUnaryOp::MutRef` or `TirUnaryOp::Deref` arm over a
place, as in `lean::Translator::place`, `lean`'s `referenced_place` and
`lent_place`, `contract_checks::bind_ahead`, and `place::names_storage`. The
second step moves them onto the steps too.

A walk that passed through any unary passed through a negation too, which no
place takes. Those walks stop at a negation now.

Where two walks asked one question, their steps differed by accident, and one
query now answers both:

- `root` is the object a place reaches, past every step.
  `mut_ref_writeback::place_root` and its `disjoint` stopped at a payload, so
  a `&mut` through one missed a sibling argument reaching the same storage.
- `field_root` is the slot a move out of a field chain empties a part of.

A cast is two operations, and TIR holds them as two nodes, the kind decided
once by `TypeTable::reinterprets`: a `Reinterpret` keeps the representation,
and a `Convert` makes a value. A `Convert` is a root, so a borrow or a write
taken through one lands on a temporary (`match_mut_ref_of_numeric_cast`). A
`Reinterpret` names its operand's place (`spec-types.md` § Casts), which "A cast
that keeps the representation is a place" below makes a step. Until then it is
a root too. A cast of a reference whose referents share a base is a
`Reinterpret` of the reference, which the walks following a reference to its
place read past.

`lean::place_path` alone reads past a `Move`; every other walk stops at one.
Whether a `Move` is a step is not settled.

The walks differ in which roots and steps they accept, not in what a step is.
Each difference is the question its caller asks, so each stays a query of its
own over one decomposition. One function takes a place apart into its root and
its steps, outermost first, and allocates nothing. Every walk above becomes a
query over it and is deleted.

Each step below lands on its own pull request.

- [x] Take a place apart in one function, and move every walk in the table onto
  it. One WIR golden changes: `for_of_through_mut_ref_walks_pointee` writes
  the variant it walks in place, since its storage root now reads past the
  payload.
- [ ] Move the evaluating walks onto the same steps. The WIR goldens stay
  unchanged.
- [x] Split `Cast` into a conversion, which makes a value, and a
  reinterpretation along a newtype chain, which keeps the representation. Each
  is a root, as a cast is a value in Rust, so the base reify binds ahead is the
  `root`.
- [x] Emit every layer in reify, and delete `via_reference`. The decomposition
  learns the layers once, as steps of their own.
- [x] Port the move check to TIR, as "The checks read sugar rather than TIR"
  lists. It reads the layers.

Finishing it: reify erases no layer, and one function takes a place apart.

### A cast that keeps the representation is a place

A cast between types that share a base names the place its operand names
(`spec-types.md` § Casts). Whether a cast keeps the representation depends on
the operand's type, which the AST does not carry. So the rule is decided once,
in TIR, where a `Reinterpret` is a node of its own, and `tir_place::step` takes
it as a step.

Every judgment of a place moves to TIR first. The walker and the AST checks
still decide some before reify or beside it, over the AST through
`source_place`, and through a few matches of their own:

- The write checks: whether an assignment's target is a place, whether a write
  lands in a temporary, and whether a `&` or an immutable binding stands
  between the target and its storage.
- The scoped-place check, and the effect and purity checks.
- A closure's `&mut` captures.
- How a subscript is reached: `IndexRefMut` where the place is written, or a
  read and an `IndexAssign` store back. Rust decides the same after type
  checking: it reads every subscript and dereference as a read, then turns
  the ones a mutable use reaches into their mutable form (`IndexMut`,
  `DerefMut`). Reify reads each subscript the same way, and a pass over
  TIR turns the written ones.
- The rest: what a variable only assigned to is (`unused_variables`), whether
  a `fn mut` callee's root binding is mutable, whether a destructuring
  assignment swaps two elements in place, which operands an `assert` binds
  ahead, and whether a `for` walks its iterable in place.

The checks and the captures are steps of "The checks read sugar rather than
TIR", and this waits on them. Each step below lands on its own pull request.
Every step but the last changes no rule, and the `compile_error` fixtures pass
unchanged, positions included. One report moves: the checks over TIR run only
once the walk logged no error, as the move check does, so a refused write is
reported once the walk's errors are fixed.

- [x] Judge an assignment's target over TIR (`write_check`), and delete
  `check_write`'s classification of the target and `writes_into_temporary`.
- [x] Judge a `&mut` borrow and a `&mut self` receiver over TIR, and delete
  their refusals in the walk.
- [ ] Judge a `for` over `&mut` over TIR, and delete its refusal in the walk.
- [ ] Decide how a subscript is reached over TIR, and delete
  `mut_place_subscripts` and the landing walks over the AST.
- [ ] Decide the rest over TIR, and delete `source_place` with the matches over
  AST place nodes.
- [ ] Make `Reinterpret` a step of `tir_place::step`. The fixtures that state a
  cast is a value change to the rule, and the `Not yet implemented` notes in
  `spec-types.md` and `spec-affine.md` go.

Finishing it: `source_place` and every match over AST place nodes are gone, and
one function decides what a cast is.

### A data declaration admits an effect parameter it then ignores

`struct Holder<effect E, T>` and `variant Maybe<effect E, T>` parse and compile.
The dense type-argument space holds no position for `E` (`RealTypeParams`), so
the parameter names nothing a use site can fill and nothing a body can read. A
declaration whose parameter means nothing is a declaration the language should
not admit. Derivation sees the same shape and stops short of it: at `-O0`,
`Maybe::Just(3)` on the power-assert operand path reports
`Maybe<i32> does not implement ReflectVariant` from `core:prelude`, which names
neither the effect parameter nor the declaration that wrote it.

An `impl` head admits one on the same terms, where it named a slot no argument
filled until `register_impl_block_params` stopped counting it.

Finishing it takes a decision on the language rule: reject the parameter at its
own span when a `struct`, `variant`, newtype or `impl` declares one, and both
the silent drop and that diagnostic go away. Until then, the slot is filtered
rather than refused, which is what
`tests/fixtures/data_decl_non_real_type_param_slot.wado` and
`tests/fixtures/impl_assoc_type_non_real_param_slot.wado` pin.

### The component runtime is emitted whatever a program calls

Every `CompilerItem` function but a primitive's casts is a root of the emitted
closure, so a program that awaits, reads and writes nothing still carries the
stream, waitable and handle helpers up to the prune before `lower`. Finishing it
means each such item stating what a program must hold or reach for a phase to
call it, as `CompilerItem::casts_primitive` does for a cast.

### An argument check is a lookup away from being skipped

Every call path checks its arguments, but each reaches its own lookup to learn
what the callee declares. The count and the parameter list have to come from
the same lookup, or a call is checked against a signature that is not its
callee's. Two shapes made that concrete. One lookup returned an empty list both
for "declares no parameters" and for "not answered here", so a nullary callee's
arguments were dropped along with their side effects. Another site took the
count from a first-match lookup and the parameter list from a unique-match one,
so an overloaded `from` was checked against whichever impl the index held
first.

Both are closed where they were found. The three static spellings
(`Type::method`, `Type::<T>::method`, `ns::Type::method`) share one
`check_static_call_args`, and one lookup answers what a static declares. The
shape survives elsewhere: 15 sites across 7 files emit
`ArgumentCountMismatch`, and only one of them is that shared check. The rest
assemble the callee's parameter list themselves, and nothing in a
signature says which of the two questions — "what does this name declare" and
"which declaration does this call select" — a given lookup answers.

Finishing it: one `check_args(sig, args, spans)` every call path calls, fed by
one lookup that returns a selected signature or says it selected none. The
selection stays with the overload path, which is the only place that holds the
arguments.

### Reify still resolves names

The completeness rule holds for the facts that exist; what is left is the
facts that do not. Reify still reads `symbols` and `loaded_modules` and runs
`type_lookup()`, as the invariants table counts, in a phase whose contract is
that it resolves no names. Its one surviving resolution, `resolve_global_type`, reads a global's
declared type in that global's own module scope.

The reads that remain are also fail-safe where the contract is fail-loud: 55
`unwrap_or*` defaults against 69 `.expect`s. Most are legitimately optional
("this node has no coercion"), but the ones that are not silently change
emitted TIR: an unknown field name writes field 0, and a malformed literal
emits `0` (`unescape_byte(raw).unwrap_or(0)`). The body walk already rejected
such input, so the reify-side read is an `.expect`.

Finishing it means one recorded fact per question reify re-asks: the callee's
shape on a `CallExpr`, the field's index and type on a `FieldAccessExpr`, and
the owner and case index on every case identifier and pattern. The two borrowed
AST inputs and `resolve_global_type` then have no caller left.

### The same shape is written several times

Windrow reports the copies: nodes alike up to renamed names and changed
literals, which disagree in the ways copies do.

| Run over `wado-compiler/src/elaborator` | Groups | The largest                                              |
| --------------------------------------- | ------ | -------------------------------------------------------- |
| Defaults (40 tokens, similarity 0.8)    | 96     |                                                          |
| `--min-tokens 100`                      | 2      | `coercion.rs:97` and `:149`; `reify.rs:6005` and `:6105` |

Measured with
`wado run -O2 package-windrow/src/main.wado -- --cache build/windrow [--min-tokens 100] wado-compiler/src/elaborator`,
while Windrow lived in this repository. The installed binary reruns it as
`windrow --cache build/windrow [--min-tokens 100] wado-compiler/src/elaborator`.

Finishing it: each row is a mechanical merge, and none changes what the language
accepts — the e2e corpus is the verification.

### The decl pass answers by scan

Between the start of `annotate_modules` and the end of `build_tir_from_state`,
a module's item list and the module list are each walked many times: a `for`
over `module.items` recurs across the decl pass and its driver. A module's
`use` declarations alone are walked by several of those, once per
collector that needs namespace imports and again per iteration of the newtype
fixpoint. So a new declaration fact defaults to a new scan rather than a place
in an existing walk.

Finishing it: one walk the collectors hang off, and one `TypeLookup`
constructor that the decl pass and `TypeSystem::type_lookup` both call.

### The walker still carries the compilation unit

A walker method that reads nothing but `TypeSystem` answers on `TypeSystem`,
which has 218 methods to the walker's 1221, counting the `fn`s of their
inherent `impl` blocks under `wado-compiler/src`. The walker's `&self` methods
read the module's facts or the scope, or emit a diagnostic, so none of them
moves without a carrier for that state.

`AnnotateState` still exists, reaching `effect_check.rs` and `semantics.rs` as
a carrier, and the borrowed compilation-unit inputs (symbols, logger,
interner, invocations, entry module) are still five separate fields threaded
identically through `module_elaborator` and `Reify::new` rather than one
`ElabEnv`.

Finishing it: dissolve `AnnotateState`, with `tysys`, `module_semantics`,
`liveness` and `world_registry` landing on `Semantics` and the rest becoming
driver locals or `ElabEnv` fields.

### The hole sweep is still a hand list

`infer_hole.rs::sweep_body_facts` enumerates the `BodyFacts` maps that can
hold a `TypeId` by hand, 23 of the 30, so a map added to `with_body_facts!`
sweeps only if someone remembers. Nothing in the type system says which of the
seven it omits carry none, and one of them, `from_call_facts`, holds
`TypeId`s.

Finishing it: a substitution implementation per fact value type and a loop
generated from the same list, so an omission is a missing impl rather than a
silent leak of an unsolved variable into reify.

## See Also

- [`wep-2026-04-18-lsp-architecture.md`](./wep-2026-04-18-lsp-architecture.md)
  — the LSP path's contract on `Semantics`.
- [`wep-2026-05-16-unused-diagnostics.md`](./wep-2026-05-16-unused-diagnostics.md)
  — the policy and surface for unused diagnostics, consuming the `liveness`
  pass defined here.
- [`wep-2026-04-11-default-arguments.md`](./wep-2026-04-11-default-arguments.md)
  — the callee-scope contract that keeps param-default exprs AST-shaped.
- [`wep-2026-06-02-diagnostic-reason-chains.md`](./wep-2026-06-02-diagnostic-reason-chains.md)
  — the data-not-diagnostics shape `TypeSystem` queries return.
- [`wep-2026-05-11-nir.md`](./wep-2026-05-11-nir.md) — the type boundary
  between TIR and post-lower IR; the `annotate` / `reify` boundary is its
  upstream counterpart.
