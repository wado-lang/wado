# WEP: Handlers Travel in a Context Argument

Status: adopted, and not implemented yet. How an operation finds its handler
today is in
[Effect Handler](./wep-2026-04-11-effect-handler.md#dispatch-mechanism-funcref-vtable--wasm-global).

## Context

A `with` installs a handler for the calls its body makes. The compiler keeps the
installed handler in one Wasm global per effect. `with` sets the global before
the body and restores it after.

A global belongs to the whole instance, and a handler belongs to one line of
calls. The two agree only while an instance does one thing at a time:

- Two tasks of one instance share the globals. A service that answers a second
  request while the first one waits would hand the second the first one's
  handlers. The compiler works around this. Each call that may suspend saves the
  globals, empties them, and restores them afterwards.
- [Cooperative Threads](./wep-2026-12-25-cooperative-threads.md) add more lines
  of calls to one task, and a new thread has to begin with some handlers.
- Threads that run in parallel would write the same global at the same time.
  Saving and restoring cannot help there.

## Decision

### The context is an argument

The installed handlers form a context, an immutable record with one slot for
each effect the program handles. An empty slot means that no handler is
installed. The context is passed from caller to callee as one hidden argument.

- `with` makes a new record that differs in the slots it installs, and passes
  it to the calls in its body. Nothing is restored afterwards, because the old
  record never changed.
- An operation reads its slot. An empty slot leads to the host, the default
  implementation or a trap, as the
  [specification](./spec-effects.md#with-no-handler-installed) says.
- A handler method receives its caller's context, with its own effect's slot set
  to the next handler out. This is the scope that
  [the specification](./spec-effects.md#where-a-handler-method-runs) gives it.

No syntax changes, and no Wado call changes its meaning.

### Which functions take it

The compiler sees the whole program, so it adds the argument only where a
handler may be needed:

- a function that performs an operation of a handled effect;
- a function that calls one that takes the context;
- a function that calls a function value, where a value of that function type may
  need it;
- a function that calls an import during which the host may call back.

A `with` clause does not decide this, the calls do. `#[ambient]` code and a
`Drop` therefore receive the context like any other, through callers that
declare no effect.

Every function value takes the context, whatever effects its type names. One
shape for all means that a `fn()` can stand where a `fn() with Stdout` is
expected without a wrapper, and that an effect parameter needs no copy of the
function for each set of effects.

A program that installs no handler has no context, and compiles as if this did
not exist.

### Where no Wado code is the caller

An export and a global's initializer begin with an empty context. So does a
callback that the host calls later, such as an event listener. The `with`
around its registration has ended by then, or belongs to a task that is waiting.

A type keeps this from surprising anyone. A callback's type names the effects
the closure may perform, and the bindings name only what the host backs. A
closure that performs `Track` is not a `fn mut(Event) with Dom`, so it cannot be
registered.

A callback that the host calls during an import call is different. The import
was called from inside the `with`, and
[a handler answers at any call depth](./spec-effects.md#handler-scope).
`dispatch_event`, which runs its listeners before it returns, is such an
import. A handler that a component calls through a dependency's import is
another.

The host cannot carry the context across, so one global does, and only here:

- A call of an import that may call back sets the global to the caller's
  context, and puts the previous value back when the call returns.
- The function through which the host enters reads it, and passes it on as an
  argument.

A web import returns before its caller can wait, so these settings nest, and the
global is empty whenever no such import is running. An import that suspends
therefore leaves it alone. A listener that waits hands control back to the
dispatch that ran it, and the listeners after it still find the dispatcher's
context. Threads that run in parallel need one such global each.

One wait is part of the call. A dependency whose `async` function the program
calls may call a handler of the program while the program waits, and
[the handler installed around the call answers](./spec-modules.md#wasm-module-and-component-imports).
A program with such a dependency therefore sets the global to the waiting task's
context when a wait begins, and empties it when the wait ends. Its other tasks
are unaffected, since each has its own context as an argument.

Waits of different tasks overlap instead of nesting, so a wait does not put the
previous value back. That value may be the context of a task that has finished
since, and a later callback would find it. A call from the dependency is not
told apart by task either: with two tasks waiting for it, the call may reach the
handler of the wrong one, or none.

### The records

One type holds every slot, and each effect keeps its dispatch record. A program
that handles only `Stdout` has these, with the closure's own fields left out:

```wat
(module
  (rec
    (type $closure (struct))
    (type $Dispatch_Stdout (struct
      (field $outer (ref null $Dispatch_Stdout))      ;; the next handler out
      (field $op_write_via_stream (ref $closure))))   ;; one per operation
    (type $Context (struct
      (field $Stdout (ref null $Dispatch_Stdout))))))  ;; one per effect
```

The empty context is an immutable global whose slots are all null. Every
function that takes a context receives a non-null `&$Context`, so nothing tests
whether there is one.

An effect has a slot only if the program both handles and performs it. Installing
a handler for any other effect stores nothing, and the handler's methods go
with it. `core:kiln`'s log sink around every generator relies on this.

### Two passes over TIR

Synthesis decides what each operation and each `with` does. A later pass turns
that into arguments. The two are apart because an operation has to be claimed
before the Component Model binding, while who needs the context is known only
once every call names its callee.

`synthesis::effect_dispatch` stays where it is. It writes two nodes in place of
reads and writes of globals:

- `Context` is the context at this point of the program.
- `WithContext { slots, body }` runs `body` under the current context with
  `slots` replaced.

An operation's dispatcher then reads as follows, where `ctx` is `Context`:

```text
$effect_dispatch__E__op(args):
  if let Some(d) = ctx.E:
    with ctx { E: d.outer }: return d.op(args)
  otherwise: the host, the default implementation, or a trap
```

The pass that adds the argument, `synthesis::handler_context`, runs after
`lower::check` and before the prune ahead of `lower`. By then monomorphization
and projections are done, and drops, write-backs and `contract` checks are
written as calls. It works in three steps:

1. Find who needs the context. The graph has a node per function and one per
   function type. A function points to its callees and to the function types it
   calls through, and a function type points to the closures and functions taken
   as values of it. Whatever reaches a dispatcher, or an import that may call
   back, needs the context.
2. Extend the signatures. The argument goes last, since a method's receiver is
   recognized by being first. Every function type gains it, and so does every
   closure, needed or not. `${f:?}` prints a function's signature without it.
3. Remove the two nodes. `Context` becomes the parameter, or the local that the
   enclosing `WithContext` binds. `WithContext` becomes that `let` and its body.
   Each call passes the context in scope. A closure's body uses its own
   parameter, and never captures the context around it.

A call through a function type that needs no context passes the empty one. So
`sort_by` with a pure comparison takes no context, while the shape of the
function value stays the same for all.

What each body starts with follows from who calls it:

| Body                                                       | Its context   |
| ---------------------------------------------------------- | ------------- |
| A function that needs the context, and every closure       | The parameter |
| An export's adapter, a test, a worker's `respond`          | Empty         |
| A global's initializer                                     | Empty         |
| A callback's export, a dispatcher's entry for a dependency | The global's  |

A dispatcher that also answers a dependency's import has two callers, the
program and the host. The host gets an entry function of its own, whose
signature is fixed, and which calls the dispatcher.

`lower` writes calls that no TIR body names: `String`'s `==` in a pattern, wide
integer arithmetic, and a panic. None of them may need the context, and the pass
asserts that. A panic qualifies because `debug_eprintln` reaches the host past every
handler.

### No restore, but the jump stays

A `with` leaves nothing to restore. A `return` or `break` out of its body is
still routed through the end of the block first, because a value declared outside
the `with` drops on that path. Its `Drop` belongs to the outer context, so the
drop has to stand outside the body.

### What NIR sees

NIR holds no trace of a handler. A context is a struct, a parameter and a field
read, a dispatcher is a function, and an operation is a call of a closure. These
go:

- `GlobalRole` and `NirGlobal::role`;
- `is_dispatch_wrapper`, and the exceptions each optimizer pass makes for it;
- `wir_build/task_handlers.rs`.

One global remains where the host may call back, and NIR treats it like any
other. The store before an import call survives because the optimizer takes an
import for one that may read any global. In TIR the value-copy analysis has to
know this global: it holds a context only during a call, so a handler stored in
it does not outlive its `with`.

### Cost

- A function that needs the context passes one more argument.
- A `with` allocates one context, and a dispatch record per effect, as before.
- A dispatch allocates a context for the handler's method, because the method
  sees the next handler out. A dispatcher skips this where no installed handler
  of that operation needs a context.
- A program with a handler has one more parameter in every function value.

In return, a caller's context is visible to the optimizer. With the empty
context, a constant, `param_specialize` can reduce an operation to the host's
call. Where the `with` and the operation meet after inlining, the closure is
known, and `closure_devirt` can call the handler directly.

### Alternatives

- Keep the globals and save them at each suspension. This is right for tasks and
  for cooperative threads, and cannot work for parallel ones.
- One argument for each effect. A function would take as many as the effects it
  reaches, and a function value would need a wrapper wherever it is used at a
  type with more effects.
- Store the context where a callback is registered. The callback would keep a
  handler, and the variables it borrows, past the end of its `with`.
- Give every callback the empty context. It needs no global, but
  `dispatch_event` in the body of a `with` would escape the handler.
- A context that is a linked list, one node per installed handler. A dispatch
  would allocate nothing for the set-aside slot of a single effect, but each
  operation would search the list, and the optimizer could not read a slot as a
  field.
- Adding the argument in NIR, where closures are already functions. Handlers
  would then be a concept of NIR, and `lower`'s value-copy analysis would run
  before it knows where a handler flows.

## Roadmap

Each step leaves every effect fixture passing unchanged.

1. One global context. `with` and the dispatchers use `Context` and
   `WithContext`, and a small pass turns both into reads and writes of one global
   that holds a `$Context`. Done when no effect has a global of its own.
2. The argument. `synthesis::handler_context` replaces that pass, together with
   the global for callbacks and for a dependency's calls during a wait. Done when
   `wir_build/task_handlers.rs`, `GlobalRole` and `is_dispatch_wrapper` are gone,
   and these are shown: a listener run during `dispatch_event` reaches the
   handler around it, also after an earlier listener waited; one run while `run`
   is suspended does not; a dependency's `async` function reaches the handler
   around its call, and a second task finds none of the first one's.
3. The optimizer. Done when an operation outside every `with` compiles to the
   host's call at `-O2`, and one inside a `with` in the same function to a direct
   call of the handler's method.
