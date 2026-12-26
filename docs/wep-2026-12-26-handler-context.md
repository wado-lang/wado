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
- a function that calls a function value.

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
- An import that suspends sets it to the empty context instead, since what runs
  meanwhile is not part of the call.
- The function through which the host enters reads it, and passes it on as an
  argument.

Nothing else runs while a synchronous import does, so the global never holds
another task's context. Threads that run in parallel need one such global each.

One wait is part of the call. A dependency whose `async` function the program
calls may call a handler of the program while the program waits, and
[the handler installed around the call answers](./spec-modules.md#wasm-module-and-component-imports).
A program with such a dependency therefore keeps the waiting task's context in
the global during a wait. Its other tasks are unaffected, since each has its own
context as an argument. A call from the dependency is not told apart by task:
with two tasks waiting for it, the call may reach the handler of the wrong one.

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

## Roadmap

1. The context argument. Done when no handler is kept in a global, the
   save and restore around suspending calls (`wir_build/task_handlers.rs`) is
   gone, and the effect fixtures pass unchanged.
2. Callbacks during an import call. Done when a fixture shows a listener that
   the host runs during the call reaching the handler around it, and one that
   runs while `run` is suspended not reaching it.
3. Calls from a dependency during a wait. Done when a dependency's `async`
   function reaches the handler around its call, and a second task that runs
   meanwhile finds none of the first one's handlers.
