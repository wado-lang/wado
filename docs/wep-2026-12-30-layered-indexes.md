# WEP: Layered Indexes

Status: adopted, not implemented yet.

## Context

A compile of a one-line program spends a fifth of its time indexing the
standard library. Snapshots already keep a compile from loading, checking and
elaborating a stdlib module again
([WEP: Declaration Identity](./wep-2026-08-12-declaration-identity.md)). The
whole-program indexes are still made anew by every compile: some are rebuilt
from every module, and some are copied from the snapshot and then extended.

The table counts the instructions one file adds to a `wado test` run. The file
holds one line, `test { assert 1 + 1 == 2; }`. The count is
`valgrind --tool=callgrind wado test -p 1 -O0 --no-cache --no-run` over five
such files, less the same over one, divided by four. The whole file costs
329.5M.

| Index                                              | What a compile does | Instructions |
| -------------------------------------------------- | ------------------- | -----------: |
| Trait solver (`SolverBridge`)                      | rebuilds            |        24.0M |
| Effects (`OwnedEffectData`)                        | rebuilds            |        11.4M |
| Impls and traits (`TraitEnv`)                      | rebuilds            |         8.6M |
| Symbols (`SymbolTable`, by `analyze`)              | rebuilds            |         6.3M |
| Which walk holds a node's facts (`FactHomes`)      | rebuilds            |         6.3M |
| Liveness                                           | rebuilds its graph  |         5.0M |
| Declarations (`DefTable`)                          | copies and rescans  |         4.8M |
| Component Model interfaces (`CmInterfaceRegistry`) | copies              |         2.6M |
| Module scopes (`Scopes`)                           | rebuilds            |         1.9M |
| Total                                              |                     |        70.9M |

The cost grows with the standard library, not with the program. Each module
added to the prelude's closure makes every test slower.

## Decision

A program is a stack of layers, and each index is a stack of the same shape. A
layer adds to the ones beneath it and never changes them. A compile builds the
top layer alone.

### The Layers

There are up to three, from the bottom:

1. The stdlib snapshot: the prelude's closure.
2. The dependency snapshot: the dependency packages, and the stdlib modules
   outside the first layer.
3. The compile: the modules no snapshot serves.

A module belongs to one layer. An import names a module of its own layer or of
one beneath, because each snapshot holds everything its modules import. A
compile with no snapshot is one layer, built by the same code.

### What a Layer Holds

A layer holds what its own modules state. Facts fall into two kinds, by which
way they are found:

- Following a reference: a trait's supertraits, the effects an effect admits,
  the functions a function calls. References lead down, so a declaration's
  facts are complete when its layer is built.
- Looking for who refers here: the impls of a trait, the impls on a type. An
  upper layer may add to these. The lookup asks every layer.

A layer may state a fact about a declaration beneath it. It keeps that fact in
its own index, never in the lower one. Three cases do this:

- An impl for a type beneath: `impl Greet for String`, where the layer declares
  `Greet`. It also covers `impl From<Meters> for String`.
- A derivable trait that the layer brings in. `core:serde` is outside the first
  layer. The layer that loads it derives `Serialize` and `Deserialize` for the
  declarations beneath as well as its own.
- An `export use` of a type beneath, which publishes that type.

A layer holds statements, never answers. "Which `T` has `String: From<T>`"
gains an answer when the program writes `impl From<Meters> for String`. So an
answer worked out during a compile stays in that compile's layer.

### Why a Layer Cannot Change One Beneath

The orphan rule gives this for user packages: an impl needs a trait or a type
of its own package. A question whose trait and types all lie beneath therefore
has the same answer with or without the upper layer.

The orphan rule does not check `core:*` and `wasi:*` modules, although some of
them are in the second layer. Building a layer asserts the property directly: each
trait impl names a declaration of its layer in its trait, its target or the
trait's arguments, and each inherent impl's target is a type of its layer. The
stdlib keeps this today. A stdlib change that breaks it fails the build of the
snapshot, and its impl belongs in the module of the trait or the type.

### The Index Types

Two container types hold every layered index, so no index writes its own
layering:

- A map: the layer's own entries, and a shared handle to the map beneath. A
  lookup reads its own entries and then goes down. Inserting a key that lies
  beneath is a contract violation. For an index whose key gathers a list, the
  lookup yields the lists of every layer, from the bottom.
- A table indexed by a dense id (`DefId`, `TypeDeclId`, `ImplId`): the layer's
  own rows, and the id its first row takes. An id below that belongs to a layer
  beneath.

Ids keep continuing the numbering of the layer beneath, as `DefId` and `TypeId`
do now. A snapshot's index is immutable by type: it is reached through a shared
handle that offers no write.

### Order

Which layers serve a program must not change its output. A walk over a layered
index goes from the bottom up, so its order depends on where the layers divide.
A walk whose order reaches the output or a diagnostic therefore sorts, by
declared name and module or by source position. Wasm types are already ordered
by name for this reason.

Diagnostics that list several candidates, and the recorded IR of the fixtures,
change their order once when this lands.

### Checks

A check over the whole program judges the top layer against every layer.
Coherence compares each new impl with all impls. It does not compare two impls
beneath, which the build of their layer compared.

### Alternatives

- Make the rebuilding faster. The passes have been narrowed that way so far. It
  removes a constant factor, and the cost still grows with the standard library.
- One layer per module, combined as each program imports them. It would serve
  any set of imports without a snapshot built for that set. It needs ids that
  are relative to a module, because `DefId` and `TypeId` are dense over the
  program, and every table is indexed by them. Layers do not prevent it later.
- Leave the indexes and compile fewer, larger test programs. The fixtures have
  been merged by hand before, and new ones bring the cost back.

## Roadmap

Each step leaves the compiler whole, and gives the same bytes for a program
whichever snapshots serve it.

1. The property is asserted: building a snapshot, or a compile over one, fails
   on an impl that states nothing of its own layer.
2. The two container types exist, and `DefTable`, `SymbolTable` and `Scopes`
   are layered. The declaration and symbol passes read only the modules of the
   top layer.
3. `TraitEnv` is layered, with its checks judging the top layer.
4. The trait solver is layered. A compile derives only for its own
   declarations, and for the traits its own layer brings in.
5. The effect index is layered.
6. `FactHomes`, the liveness graph and `CmInterfaceRegistry` are layered. No
   index in the table above does work for a module beneath the top layer.

## Known Gaps

- The type table is still copied from the snapshot. Monomorphization and
  erasure rewrite it for the whole program, so its lower part does not stay
  fixed.
- Each compiling thread builds snapshots of its own, and holds its own copy in
  memory.
- The phases after elaboration still work on the standard library functions a
  program reaches. Lowering alone is 66.1M of the 329.5M above.
