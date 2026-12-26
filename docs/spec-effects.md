# Effect System

An effect is a capability a function uses, such as writing to standard output.
A function declares the effects it performs, its callers must hold them in
turn, and a handler answers an effect's operations.

The effect system does three jobs:

- It tracks access to external resources and global variables.
- It injects dependencies: a handler a caller installs reaches every callee without being passed.
- It corresponds directly to WASI capabilities.

> Not yet implemented: global variables are not tracked. A function reads and
> writes a global without declaring an effect.

Rationale: [WEP: Effect System Design](./wep-2026-01-27-effect-system-design.md).

## Effect Definition

An effect is declared as an `interface`, whose operations are free functions:

<!-- {"fixture":"spec_effects_definition.wado"} -->

```wado
// WASI CLI effects (see wasi:cli for the real definitions)
interface Stdout {
    fn write_via_stream(data: Stream<u8>) -> Future<Result<(), ErrorCode>>;
}

interface Stderr {
    fn write_via_stream(data: Stream<u8>) -> Future<Result<(), ErrorCode>>;
}

interface Environment {
    fn get_environment() -> List<[String, String]>;
    fn get_arguments() -> List<String>;
    fn get_initial_cwd() -> Option<String>;
}

// A custom effect interface
interface Http {
    fn get(url: String) -> String;
    fn post(url: String, body: String) -> String;
}

struct Echo {}

impl Http for Echo {
    fn get(&self, url: String) -> String { resume `GET ${url}` }
    fn post(&self, url: String, body: String) -> String { resume `POST ${url} ${body}` }
}

test {
    with Http => &Echo {} do {
        assert Http::get("/a") == "GET /a";   // an operation is called as `Effect::op(...)`
        assert Http::post("/b", "x") == "POST /b x";
    }
}
```

An interface may also declare types: `struct`, `enum`, `variant`, `flags`,
`resource`, and `type Name = T;`, which declares a newtype, since an interface
has no associated types. It declares nothing else. Inside the interface a type
is named by its own name, looked up in the interface before the module.
Outside, a path through the interface is its only name, as `Geo::Point`, in a
type, a literal, a pattern and a call alike. A namespace import adds its prefix,
as `geo::Geo::Point`.

A type in an interface takes no visibility modifier: it reaches as far as its
interface. In an interface that carries `#[cm]`, every field must be `pub`,
since a WIT record has no private field. A type an exported interface's
signature names belongs to that interface, or to another one, and naming a type no interface
declares is an error.

> Not yet implemented: a type declared in an interface
> ([WEP](./wep-2026-10-22-component-export-names.md)).

### Default Implementations

An `interface` dispatches differently from a trait, but writes its members exactly as a trait does. An operation is a signature ending in `;`, or a signature followed by a block. That block is the operation's default implementation. What answers an operation dispatched with no handler installed is in [With No Handler Installed](#with-no-handler-installed).

<!-- {"fixture":"spec_effects_default_impl.wado"} -->

```wado
interface Log {
    fn emit(message: String) {
        debug_eprintln(message);      // no handler installed: degrade, don't trap
    }

    fn level() -> i32;                // no default: unhandled dispatch traps
}

test "a default answers with no handler installed" {
    Log::emit("degraded to stderr");
}

#[expect_trap]
test "an operation without one traps" {
    Log::level();
}
```

A default also answers an operation that a handler leaves out, directly or through `..forward` from the outermost handler (see [Operations a Handler Leaves Out](#operations-a-handler-leaves-out)). So a layer that decorates only one operation can be installed on its own.

A default is a handler body, so it runs in the outer scope like every other handler method (see [Where a Handler Method Runs](#where-a-handler-method-runs)). An `Effect::op(...)` inside a default reaches the next handler out, not the handler the default is filling, so a forward never recurses into itself. This is the one place the analogy with a trait's default method stops. A trait default calling `self.other()` reaches the impl's override, and a filled operation's call does not.

A parameter may declare a default, which the call fills in ([Restrictions](./spec-functions.md#restrictions)).

Beyond a name, parameters and a return type, an operation declares nothing else. Each of these is a compile error, for the reason given:

- A body on an operation a Component Model import backs (one carrying `#[cm(...)]`, and every operation of a resource the host implements). With no handler installed, the host answers it, so the body could never run.
- A body on an `async` operation. A call to it evaluates to an `AsyncCall`, which a plain body does not produce.
- A `self` receiver on an `interface` operation. It is called as `Effect::op(args)`, with no receiver to bind it to.
- A `with` clause. A call demands only the operation's interface, so one would let a default perform a capability its caller never declared. A default has to be performable wherever it is dispatched, which means code that performs no effects, or `#[ambient]` code.
- A `#[storage(...)]` or `#[side_effect(...)]` attribute. An operation dispatches to a handler, whose own body states what it keeps and does, so one here would constrain call sites on a promise the handler never makes.
- Type parameters. An operation dispatches to one handler method, not to one per instantiation.

### Async Operations

An operation that maps to a WIT `async func` is declared `async fn`, and its return type must be `AsyncCall<T>`. How a caller waits on the result is in [Async Imports](./spec-components.md#async-imports).

<!-- {"fixture":"spec_effects_async_operation.wado"} -->

```wado
#[cm("example:demo/fetch")]
pub interface Fetch {
    #[cm("example:demo/fetch#get")]
    async fn get(url: String) -> AsyncCall<Result<String, i32>>;
}

struct Canned {}

impl Fetch for Canned {
    fn get(&self, url: String) -> Result<String, i32> { resume Result::Ok(`body of ${url}`); }
}

test {
    with Fetch => &Canned {} do {
        assert Fetch::get("/a").wait() == Result::Ok("body of /a");
    }
}
```

A function that calls an async operation is not itself async. `async` marks only the operation, and the `export async fn` of a world export (see [`task return`](./spec-worlds.md#task-return-statement)).

## Effect Declaration in Functions

A function or method lists the effects it performs in a `with` clause after its
return type. A function without one performs no effects:

<!-- {"fixture":"spec_effects_declaration.wado"} -->

```wado
// Declare required effects with `with`
fn greet(name: String) with Stdout {
    println(`Hello, ${name}!`);
}

// Multiple effects
fn show_env() with (Stdout, Environment) {
    let args = Environment::get_arguments();
    println(`Arguments: ${args:?}`);
}

// A method declares its effects the same way
impl Logger {
    fn log(&self, message: String) with Stderr {
        eprintln(`${self.prefix}${message}`);
    }
}

// No `with` = no effects
fn add(a: i32, b: i32) -> i32 {
    return a + b;
}

test {
    greet("Ann");
    show_env();
    Logger { prefix: "> " }.log("hi");
    assert add(1, 2) == 3;
}
```

The effects a `with` clause lists form its row. A row of one is written bare,
and a row of more than one in parentheses, wherever the row appears. So a comma
after a bare effect always belongs to the enclosing list, never to the row:

<!-- {"fixture":"spec_effects_declaration.wado"} -->

```wado
fn apply<T, effect E>(f: fn(T) -> T with E, x: T) -> T with E { return f(x); }
fn both(f: fn() with (Stdout, Stderr), x: i32) -> i32 { return x; }

test {
    assert apply(|n| n + 1, 1) == 2;
    assert both(|| { println("out"); eprintln("err"); }, 3) == 3;
}
```

Every member of a row is an effect.

## Importing Effect Operations

An operation is called as `Effect::op()`. An imported operation may also be
called by its bare name:

<!-- {"fixture":"spec_effects_import_ops.wado"} -->

```wado
// Import effect operations
use {Stdout, Stdout::{write_via_stream}} from "wasi:cli";
use {Environment, Environment::{get_environment, get_arguments}} from "wasi:cli";

pub fn println(message: String) with Stdout {
    let [rx, tx] = Stream::<u8>::new();
    let done = write_via_stream(move rx);  // No need for Stdout:: prefix
    tx.write_all(`${message}\n`.bytes().collect());
    (move tx).drop();
    (move done).drop();
}

pub fn env(name: String) -> Option<String> with Environment {
    let vars = get_environment();  // No need for Environment:: prefix
    for let [key, value] of vars {
        if key == name {
            return Some(value);
        }
    }
    return None;
}

test {
    println(`${get_arguments().len()} arguments`);
    assert env("SPEC_EFFECTS_UNSET_VARIABLE") == null;
}
```

### Import Rules

- `use {Effect::{op1, op2}} from "..."` imports operations by name. A wildcard, `use {Effect::{*}}`, is not allowed.
- An imported operation demands what `Effect::op()` demands (see [Effect Propagation](#effect-propagation)).
- An operation may be renamed as any import may ([Renaming Imports](./spec-modules.md#renaming-imports)). Two effects' operations of the same name are told apart by renaming one, or by calling it as `Effect::op()`:

<!-- {"fixture":"spec_effects_import_ops_rename.wado"} -->

```wado
// Example with name collision handling
use {Stdout, Stdout::{write_via_stream}} from "wasi:cli";
use {Stderr, Stderr::{write_via_stream as stderr_write}} from "wasi:cli";

pub fn log(message: String) with (Stdout, Stderr) {
    let [out, out_tx] = Stream::<u8>::new();
    let [err, err_tx] = Stream::<u8>::new();
    let out_done = write_via_stream(move out);  // Calls Stdout::write_via_stream
    let err_done = stderr_write(move err);      // Calls Stderr::write_via_stream (renamed)
    assert out_tx.write_all(`out: ${message}\n`.bytes().collect()) == CopyResult::Completed;
    assert err_tx.write_all(`err: ${message}\n`.bytes().collect()) == CopyResult::Completed;
    (move out_tx).drop();
    (move err_tx).drop();
    (move out_done).drop();
    (move err_done).drop();
}
```

## Effect Propagation

Every function declares its effects. Nothing is inferred from the body. A call demands of its caller:

- for a function, the effects in its `with` clause;
- for an operation of an interface, that interface (see [Handlers](#handlers));
- for an operation of a resource, that resource (see [Resources as Effects](#resources-as-effects)).

An operation's default body holds its own interface, since it runs where the operation was dispatched.

<!-- {"fixture":"spec_effects_propagation_missing.wado"} -->

```wado
fn helper() {
    println("x");      // ERROR: missing effect 'Stdout' required by 'println'
}
```

<!-- {"fixture":"spec_effects_propagation.wado"} -->

```wado
fn next_id() -> i32 with Counter {
    return Counter::next();   // demands `Counter`
}

pub fn report() with (Stdout, Preopens) {
    println("report");
}

test {
    let mut seq = Seq { n: 0 };
    with Counter => &mut seq do {
        assert next_id() == 1;
    }
    report();
}
```

A test block may perform any effect without declaring it (see [Syntax Rules](./spec-testing.md#syntax-rules)).

### Resources as Effects

Every `resource` is an effect. Its constructors, static methods and instance methods are host calls, so calling any of them demands the resource. `Stream<T>` and `Future<T>` are resources like any other. A resource a composed component implements is the exception: it demands what the component's own host imports map to, as its interface does ([Components](./spec-modules.md#components)).

A resource declared without `#[cm(...)]`, on itself or on any operation, has no
host implementation, and a guest value backs every handle of it
([Backed Handles](./spec-components.md#backed-handles)). An installed handler
answers its operations. With none installed, an operation runs its default, and
one without a default traps, as an interface operation does
([Default Implementations](#default-implementations)). Its `self` is the
resource. A default of `drop` releases the resource it takes, so its body does
not drop that resource again.

> Not yet implemented: a default on `drop`, and a default on an operation of a
> generic resource.

<!-- {"fixture":"spec_effects_resource.wado"} -->

```wado
use { TcpSocket, IpAddressFamily } from "wasi:sockets";

fn connect() -> bool with TcpSocket {
    let socket = TcpSocket::create(IpAddressFamily::Ipv4);   // OK
    return socket matches { Ok(_) };
}

test {
    assert connect();
}
```

<!-- {"fixture":"spec_effects_resource_missing.wado"} -->

```wado
fn bad() {
    let _ = TcpSocket::create(IpAddressFamily::Ipv4);        // ERROR: missing resource 'TcpSocket'
}
```

A resource's drop is its `drop` operation taking `self` by value. A `drop`
taking `&self` or `&mut self`, or no `self`, keeps the handle. It is an ordinary
operation, which no scope exit calls.

The drop is an operation of the resource's effect too, but an ambient one: a
function declares no effect for a drop it performs. Every drop of the resource
reaches an installed handler, a written `x.drop()` and an implicit one alike
([Drop](./spec-affine.md#drop)), so a test double that counts drops sees both. A
double that leaves its other operations to `..trap` answers `drop` itself.

With no handler installed, a drop of the host's object ends it through the
Component Model's `resource.drop`. A drop of a backed handle ends with the value
backing it, which the collector reclaims. A resource no host implements is
dropped only where it declares that operation.

### Implied Resources

A held effect also holds every resource its operations mention in a parameter or return type. The rule applies again to each resource reached, so the grant is transitive:

```text
with Stdout
  → Stream, Future        write_via_stream(Stream<u8>) -> Future<…>
    → StreamWritable      Stream::new() returns one
    → FutureWritable      Future::new() returns one
```

So `println` needs only `with Stdout`, though its body creates a stream and drops a future. An effect whose signatures mention no resource implies nothing: `with Environment` holds `Environment` alone.

A family of resources under [`extends`](./spec-components.md#resource-inheritance) is one effect: a resource implies every other member, ancestors, descendants and siblings alike. So `with Node` covers what a `Node` inherits and what a handle [narrowed](./spec-patterns.md#type-patterns) from it offers.

An operation still belongs to the resource declaring it, and so does its demand, whatever resource the handle is and however the call is spelled: `n.tag()`, `Node::tag(&n)` and `EventTarget::tag(&n)` on a `Node` all demand `EventTarget`. That resource's handler is the one the call reaches, so a handler of `Node` answers only what `Node` declares, and a `with Node => … do` block grants no other member of `Node`'s family. Where its body reaches `EventTarget`'s operations with no handler for them, the [`unhandled_operation`](./spec-diagnostics.md#the-unhandled_operation-lint) lint warns.

<!-- {"fixture":"spec_effects_operation_owner.wado"} -->

```wado
fn describe(n: Node) -> String with Node {
    return match n {
        input: HtmlInputElement => `${input.tag()}:${input.value()}`,
        _ => n.tag(),
    };
}

test {
    with Node => &Typed {}, HtmlInputElement => &Typed {} do {
        assert describe(an_input()) == "input:typed";
        assert describe(a_node()) == "input";
    }
}
```

Only resources are implied. They are found inside references, containers, tuples, newtypes, struct fields and variant payloads, but a struct, enum, variant or primitive is never granted in its own right. Each effect implies its own resources and no others, so a function without `with` cannot call `Stream::<u8>::new()` just because some other effect would have implied `Stream`.

### Resources a Function Holds

A function holds what its `with` clause declares and what that implies, and nothing else. A resource its signature mentions is not held. A function may take, return, store and drop a handle, but calling one of the handle's operations demands the resource. That holds however the handle was reached: a parameter, a field behind `&self`, or a capture. So a function without `with` calls no host.

<!-- {"fixture":"spec_effects_signature_resources.wado"} -->

```wado
fn consume(s: Stream<u8>) with Stream {         // also holds StreamWritable
    let [rx, tx] = Stream::<u8>::new();
    (move tx).drop();
    (move rx).drop();
    (move s).drop();
}

fn make_pair() -> [Stream<u8>, StreamWritable<u8>] with Stream {
    return Stream::<u8>::new();
}

// `Headers` is a newtype of the `Fields` resource.
fn headers_to_map(headers: &Headers) -> HashMap<String, String> with Fields {
    let mut map = HashMap::<String, String>::new();
    for let [name, value] of headers.copy_all() {
        map[name as String] = String::from_utf8_lossy(&value);
    }
    return map;
}

test {
    let [rx, tx] = make_pair();
    (move tx).drop();
    consume(move rx);
    let headers = Headers::new();
    let _ = headers.append("x-id" as FieldName, [55]);
    assert headers_to_map(&headers)["x-id"] == "7";
}
```

<!-- {"fixture":"error_effects_resource_through_self.wado"} -->

```wado
affine struct Wrap { f: Fields }

impl Wrap {
    fn touch(&self) {
        let _ = self.f.set("x", [b"1"]);
    }
}
```

Four bodies hold an effect they do not name:

- A method of a resource's own `impl R` is one of `R`'s operations. Its body holds `R`, and a call of it demands `R`.
- A [handler](#handlers) method of `E`. It builds what `E`'s operations hand back, so it holds the resources they mention, transitively, but not their `extends` families, and not a resource a host implements. Nobody outside holds `E` for what a handler answers, so an operation of such a resource would reach the host on no one's declaration. `E` itself, and any other member of its family, it declares where it calls one ([Where a Handler Method Runs](#where-a-handler-method-runs)).
- The body of a `with E => h do` block. It holds `E` ([Installing a Handler](#installing-a-handler)) and what a handler method of `E` holds, so whoever starts a value through `E` can finish it. What it holds this way is held, not answered: an operation of such a resource reaches that resource's own handler, as it would outside the block.
- A drop. A resource's drop is ambient ([Resources as Effects](#resources-as-effects)), and `Drop::drop` is declared `#[ambient(_)]` ([Ambient Functions](#ambient-functions)), so an impl's body performs what its release needs.

A closure holds nothing it was handed, as a function does not. A handle it captures is no grant, so its type's row lists each operation it calls on one, narrowed or not:

<!-- {"fixture":"spec_effects_narrowing_captured.wado"} -->

```wado
fn call(f: fn() -> String with _) -> String with _ {
    return f();
}

fn describe(n: Node) -> String with HtmlInputElement {
    return call(|| match n {                       // performs HtmlInputElement
        input: HtmlInputElement => input.value(),
        _ => "",
    });
}

test {
    with HtmlInputElement => &Typed {} do {
        assert describe(an_input()) == "typed";
        assert describe(a_node()) == "";
    }
}
```

Nothing a body does adds to what its function holds.

### Ambient Functions

`#[ambient(E, …)]` on a function lets its body perform the listed effects without declaring them. `#[ambient(_)]` admits every effect. On a trait method, the attribute admits its effects in the body of every impl of that method. A call demands only what the function's own `with` clause declares. Any other effect the body performs is checked as usual. A function value the body hands on is still bound by the function type it is moved into, which holds none of what the attribute lists. On a global, the attribute admits the listed effects in its initializer ([Global Variables](./spec-expressions.md#global-variables)).

An argument names an effect the way a `with` clause does, by the name the function's module gives it, an import alias included. A name that reaches no effect there is an error. An effect of the same name declared in another module is a different effect, and stays required.

Only the declaration is waived, not the capability. A listed effect the host provides is imported wherever a call reaches the body, as a declared one would be, and a host that does not offer it refuses the component. A component boundary keeps the waiver: a call into an imported Wado library demands what the library's exports declare, and the consumer's component forwards the imports only `#[ambient]` code reaches. A Kiln generator's world has no clock, so a generator logging through `core:log`'s `TextSink<WallClock>` is refused.

It is for what must work from any function: debugging output, which `debug_println` (`#[ambient(Stdout)]`) and `debug_eprintln` (`#[ambient(Stderr)]`) write, logging through `core:log` (`#[ambient(Log)]`), and effects no caller can tell apart from none, such as the seed `HashMap::new` reads. Whether a call whose result goes unused runs is [unspecified](./spec-overview.md#behavior-classes), so its output may never appear.

`debug_println` and `debug_eprintln` are for debugging. No [handler](#handlers) intercepts them, those of `Stdout`, `Stderr` and `Stream<u8>` included, nor the message of a panic or a failed `assert`: they go straight to the host. A program writes its output with `println` and its logs through [`core:log`](./stdlib-core-log.md), which its caller can handle.

<!-- {"fixture":"spec_effects_ambient.wado"} -->

```wado
use { debug_eprintln } from "core:cli";

fn compute(x: i32) -> i32 {
    debug_eprintln(`computing ${x}`);   // no `with` needed
    return x * 2;
}

test {
    assert compute(21) == 42;
}
```

The attribute is for the standard library. A program writing it is warned under [`undeclared_effects`](./spec-diagnostics.md#the-undeclared_effects-lint), a provisional rule.

## Generic Effects (Effect Polymorphism)

`<effect E>` declares an effect parameter. `E` stands for zero or more concrete effects, inferred at each call site from the function-typed arguments.

<!-- {"fixture":"spec_effects_generic.wado"} -->

```wado
fn wrapper<effect E>(f: fn() with E) with E {
    f();
}

fn map<T, U, effect E>(arr: List<T>, f: fn(T) -> U with E) -> List<U> with E {
    let mut out: List<U> = [];
    for let x of arr {
        out.push(f(x));
    }
    return out;
}

test {
    wrapper(|| { println("x"); });   // E = Stdout, which a test block holds
    assert map([1, 2], |x: i32| x * 10) == [10, 20];   // E = (none)
}
```

An effect parameter sits beside type parameters in the list (`<T, effect E>`).
It stands for a row of effects, not a type, so it takes no bound. Where several function-typed arguments name the same `E`, it resolves to the
union of their effects. A function may declare several effect parameters. Each
resolves on its own from the arguments that name it, so a function can keep the
effects of two closures apart.

The caller of a generic function must hold what its parameter resolves to:

<!-- {"fixture":"spec_effects_generic_missing.wado"} -->

```wado
fn bad() {
    wrapper(|| { println("x"); });   // ERROR: E = Stdout, and `bad` does not hold it
}
```

A closure argument's effects are those inferred from its body (see [Closures](./spec-functions.md#closures)).

What an effect parameter resolves to at a call is substituted in the type the
call returns, as a type argument is. A value built around a function value
carries its row, so whatever later calls through it demands what the function
performs:

<!-- {"fixture":"effect_param_carried_by_type.wado"} -->

```wado
fn mapped<U, effect E, F: fn(i32) -> U with E>(f: F) -> Mapped<SliceValueIter<i32>, F> {
    let xs: List<i32> = [1, 2];
    return Mapped { inner: xs.iter_value(), f };
}

fn pure_total() -> i32 {
    let mut t = 0;
    for let y of mapped(|x: i32| x + 1) {
        t += y;
    }
    return t;
}

test {
    assert pure_total() == 5;
}
```

A loop over `mapped(|x: i32| x + 1)` demands nothing. `mapped(loud)` with
`loud: fn(i32) -> i32 with Stdout` is a `Mapped<…, fn(i32) -> i32 with Stdout>`,
and a loop over it demands `Stdout`.

That row is part of the value's type. Two instances whose arguments differ only
in a row are two types, and a bound on the argument selects the impl written for
its row. An impl may name an effect parameter in its target. It then stands for
the receiver's row at that place, and the impl's methods demand what that row
holds:

<!-- {"fixture":"error_effect_generic_impl_receiver_row.wado"} -->

```wado
impl<effect E> Slot<fn() with (E)> {
    fn fire(&self) with E {
        (self.v)();
    }
}

fn quiet() {
    let s = Slot { v: || { println("loud"); } };
    s.fire();   // ERROR: `E` is `Stdout` here, and `quiet` does not hold it
}
```

`Slot { v: || {} }.fire()` demands nothing.

An effect written beside the parameter is one the receiver's row must hold, and
the parameter stands for the rest:

<!-- {"fixture":"error_fn_type_impl_row_binder_beside_written_effect.wado"} -->

```wado
impl<effect E> Tr for fn() with (E, Stdout) {
    fn t(&self) -> String {
        return "has stdout";
    }
}
```

A closure that prints reaches `t`, and `(|| {}).t()` is an error.

A function generic over `E` holds for every row a caller may pick for it, the
empty one among them. So a value it moves into a slot whose row is `E` may
perform only `E`, and an `E` nothing at a call determines stands for no effect:

<!-- {"fixture":"error_effect_flow_into_param_row.wado"} -->

```wado
fn make<effect E>() -> fn() with E {
    return || { println("leak"); };   // ERROR: `E` may be no effect at all
}
```

For the same reason, a row holding `E` reaches only an impl generic over the
row at that place, never one written for a row. A body that would select by its
caller's row states it as a bound on the function's type (`F: Name`), which the
caller's row then meets:

<!-- {"fixture":"error_closed_row_impl_on_effect_param.wado"} -->

```wado
impl Name for fn() {
    fn name(&self) -> String {
        return "pure";
    }
}

impl Name for fn() with Stdout {
    fn name(&self) -> String {
        return "loud";
    }
}

fn pick<effect E>(f: fn() with E) -> String {
    return f.name();
}
```

`pick` is an error: `E` may be `Stdout` as well as nothing.

A bound may name the function's own effect parameter, as in
`T: Tr<fn() with E>`. In the body, the bound states `Tr` for that `E` alone. It
says nothing of `Tr<fn() with Stdout>`, or of `Tr` for another parameter. A
call checks the bound at the row it binds `E` to, so `Loud`, which implements
`Tr<fn() with Stdout>`, meets it where the call binds `E` to `Stdout`
(`effect_param_bound_substituted_at_call.wado`,
`error_effect_param_bound_rigid_in_asking_frame.wado`). A dispatch through the
bound in the body, `t.go()`, runs the impl for that row
(`effect_param_bound_dispatch_in_instance.wado`).

### `with _`

`with _` introduces a fresh effect parameter and forwards it, so it is sugar for `<effect E> with E`. Every `_` in one signature is the same parameter, distinct from any `<effect E>` the signature declares:

<!-- {"fixture":"spec_effects_with_underscore.wado"} -->

```wado
fn wrapper(f: fn() with _) with _ { f(); }      // == fn wrapper<effect E>(f: fn() with E) with E

fn combine(f: fn() with _, g: fn() with _) with _ {
    f();
    g();
}

test {
    wrapper(|| { TRACE.push_str("w"); });
    combine(|| { TRACE.push_str("f"); }, || { TRACE.push_str("g"); });
    assert TRACE == "wfg";
}
```

### An Effect Parameter Is Only Forwarded

A body uses its effect parameter only by forwarding it: calling a function or closure whose effects are `E`, or passing a `fn() with E` on. `E` stands for an unknown set of effects, so the body cannot:

- call an operation through it (`E::op()`), since `E` has no operations;
- install a handler for it: `with E => h do { ... }` is a compile error;
- ask or branch on what `E` resolves to.

A function that installs a handler takes a concrete effect instead:

<!-- {"fixture":"spec_effects_install_concrete.wado"} -->

```wado
fn with_mock_counter(f: fn() with Counter) {
    let mut c = MockCounter { value: 0 };
    with Counter => &mut c do { f(); }
}

test {
    with_mock_counter(|| { SEEN = Counter::next() + Counter::next(); });
    assert SEEN == 3;   // the mock answered 1, then 2
}
```

## Effects on Trait Methods

A trait method's `with` clause is the contract every impl of it writes to. An impl method may not declare an effect the trait method leaves out, and a call to the method requires what the trait declares, whichever impl runs.

<!-- {"fixture":"spec_effects_trait_method.wado"} -->

```wado
trait Source {
    fn next(&mut self) -> i32 with Stdout;
}

impl Source for Loud {
    fn next(&mut self) -> i32 with Stdout {         // matching the declaration
        println("tick");
        self.n += 1;
        return self.n;
    }
}

fn draw<S: Source>(s: &mut S) -> i32 with Stdout {  // required: `s.next()` needs it
    return s.next();
}

test {
    let mut loud = Loud { n: 0 };
    assert draw(&mut loud) == 1;
}
```

A call reaches a method through a type parameter's bound in three shapes: a method call on a receiver whose type is the parameter, a static call written `T::make()`, and a `for-of` over an iterable whose type is the parameter. None of them knows which impl runs, so each demands what the trait method declares.

An `interface` is exempt. Its operations declare no effects, and a handler method answers an operation rather than implementing a trait contract.

### The Trait Head

A `with` clause on the trait itself says what every impl of it may do. A method's own clause overrides it.

| Head                          | Every impl of it       |
| ----------------------------- | ---------------------- |
| `trait Foo { … }`             | as `with _`, diagnosed |
| `trait Foo with () { … }`     | performs no effects    |
| `trait Foo with Stdout { … }` | gets exactly `Stdout`  |
| `trait Foo with _ { … }`      | brings its own effects |

An open head is a fresh effect parameter, as [`with _`](#with-_) is in a signature. It hands each impl its own effects and names none of them:

<!-- {"fixture":"spec_effects_trait_head_open.wado"} -->

```wado
trait Source with _ {
    fn next(&mut self) -> i32;
}

impl Source for Loud {
    fn next(&mut self) -> i32 with Stdout {         // E = Stdout
        println("tick");
        self.n += 1;
        return self.n;
    }
}

fn draw<S: Source>(s: &mut S) -> i32 with _ {       // as effectful as `S`
    return s.next();
}

export fn run() with Stdout {
    let mut loud = Loud { n: 0 };
    println(`${draw(&mut loud)}`);                  // Stdout, from `Loud`'s impl
    assert pure_draw() == 3;
}

fn pure_draw() -> i32 {                             // `Quiet`'s impl declares nothing
    let mut quiet = Quiet { n: 0 };
    return draw(&mut quiet);
}
```

A fixed head demands the same effects of every caller. An open one is resolved from the type each call names, so `draw(&mut quiet)` demands nothing when `Quiet`'s impl declares nothing. Inside `draw`, `s.next()` names only the bound `S: Source`, which has no impl to read. Its effects stay unresolved, and `draw` forwards them with `with _`. A generic caller of `draw` that forwards them again writes its own `with _`.

A head that writes nothing reads as `with _`, so a bare trait is open rather than effect-free. The [`undecided_effects`](./spec-diagnostics.md#the-undecided_effects-lint) lint reports one.

A method of a trait whose head is not `with ()` may write `with ()` itself. That method is pure in every impl, so a call to it demands nothing whatever the impl's other methods perform:

<!-- {"fixture":"effect_trait_method_pure_override.wado"} -->

```wado
trait Source with _ {
    fn next(&mut self) -> i32;

    fn label(&self) -> String with () {
        return "source";
    }
}

fn name_of<S: Source>(s: &S) -> String {           // demands nothing of `S`
    return s.label();
}

export fn run() with Stdout {
    let mut loud = Loud { n: 0 };
    assert name_of(&loud) == "source";
    println(`${loud.next()}`);
}
```

On any other function or method, or a function type, `with ()` is rejected, since writing no clause already says it.

A type implements a trait once, so two impls that differ only in their effects are rejected. The effects are what the impl brings, not a choice a call makes.

## Handlers

A handler answers an effect's operations in place of the host or the operation's default implementation. It is an ordinary value whose type implements the effect, and a `with ... do` block installs it while the block runs. This is how a program injects a dependency, mocks one in a test, or layers behavior over one.

### Handler Implementations

`impl E for T` makes values of `T` handlers for `E`, where `E` is an effect interface or a resource. A plain trait is neither, even one spelled like an effect, and implementing it grants nothing.

A handler method implements one operation. It takes the operation's parameters and return type, after a receiver the operation does not have: `&self` or `&mut self` to reach the handler's state, or none when the method needs no state. A resource's instance method receives the handle as an explicit parameter after that receiver. A resource's `drop` is one of its operations, so a handler answers each drop, the one scope exit writes included, and the method takes the handle by value.

Every method of a handler `impl` names an operation of its effect, and a method naming none is an error. No dispatch could reach it, so it is far more likely a misspelled operation than a helper, and the operation it meant would fall to the rest clause unnoticed. A helper goes in an inherent `impl` of the handler's type. For a resource, the operations are the methods its `resource` block declares, not those of an `impl` on the resource.

<!-- {"fixture":"effect_handler_method_not_an_operation.wado"} -->

```wado
impl Counter for C {
    fn next(&mut self) -> i32 {
        self.v += 1;
        resume self.v
    }
    fn nxet(&mut self) -> i32 {
        resume 0
    }
}
```

<!-- {"fixture":"spec_effects_handler_impl.wado"} -->

```wado
interface Stdin {
    fn read_line() -> String;
}

struct MockStdin {
    responses: List<String>,
    index: i32,
}

impl Stdin for MockStdin {
    fn read_line(&mut self) -> String {
        let line = self.responses[self.index];
        self.index += 1;
        resume line
    }
}

impl Fields for CountingFields {
    fn new(&mut self) -> Fields with Fields {                     // answers `Fields::new()`
        self.calls += 1;
        resume Fields::new()
    }
    fn has(&mut self, this: &Fields, name: FieldName) -> bool with Fields {  // answers `f.has(name)`
        self.calls += 1;
        resume this.has(name)
    }
    fn drop(&mut self, this: Fields) {                            // answers `f.drop()`, and scope exit
        (move this).drop();
        resume ()
    }
    ..trap
}

test {
    let mut mock = MockStdin { responses: ["a", "b"], index: 0 };
    with Stdin => &mut mock do {
        assert Stdin::read_line() == "a";
        assert Stdin::read_line() == "b";
    }
    let mut counting = CountingFields { calls: 0 };
    with Fields => &mut counting do {
        let f = Fields::new();
        assert !f.has("x-id" as FieldName);
    }
    assert counting.calls == 2;
}
```

A generic impl such as `impl<T> Greeter for Holder<T>` makes every instance of `Holder` a handler. A generic effect is implemented per instance: `impl Stream<u8> for MockStream` handles `Stream<u8>` and no other `Stream`.

A handler method may declare effects in a `with` clause, like any function.

### `resume`

`resume value;` hands `value` to the operation's caller and ends the handler method. The value is checked against the operation's return type. It is a statement, like `return value;`, and has no value of its own, so `let x = resume 1;` is a parse error.

Every path through a handler method ends in a `resume` or diverges. A path that reaches the end of the body is a compile error, even for an operation that returns `()`, which writes `resume ()`. `return` and `?` are compile errors in a handler method, since each would end it without a `resume`. A closure written inside one is a function of its own, so both stay legal in its body.

<!-- {"fixture":"effect_handler_return_err.wado"} -->

```wado
impl A for H {
    fn a_op() -> i32 {
        return 1;                       // error: `return`
    }

    fn b_op() -> Result<i32, String> {
        let v = parse()?;               // error: `?`
        resume Ok(v)
    }

    fn c_op() {                         // error: the `else` path ends without `resume`
        if builtin::black_box(true) {
            resume ()
        }
    }
}
```

`resume` is valid only in a handler method's body. Anywhere else it is a compile error, including in a closure written inside a handler method. A caller is resumed at most once: continuations are one-shot.

Which names `resume` leaves free is in [Contextual Keywords](./spec-lexical.md#contextual-keywords).

### Installing a Handler

`with E => h do { body }` installs `h` as the handler for `E` while `body` runs. The `=>` reads as "calls to `E` go to `h`": it binds a dispatch, and it is not an assignment. One `with` installs several, separated by commas:

<!-- {"fixture":"spec_effects_install.wado"} -->

```wado
with Stdin => &mut mock do { assert Stdin::read_line() == "a"; }
with Stdin => &mut s, Stdout => &mut o do { Stdout::write(Stdin::read_line()); }
assert o.lines == ["b"];
```

- `E` names an effect as a `with` clause does, with its type arguments when it has them (`Stream<u8>`). A name that reaches no effect is a compile error.
- `h` must implement `E` at those arguments. A handler whose type is a type parameter is rejected, even when its bound names `E`, because which impl would answer is not known.
- `h` is a unary expression: a name, a reference (`&h`, `&mut h`), a call, a method call, or a field or index access. Anything else, a cast for instance, goes in parentheses: `with E => (h as &mut MockE) do { ... }`.
- `E` is a concrete effect, never an effect parameter (see [An Effect Parameter Is Only Forwarded](#an-effect-parameter-is-only-forwarded)).

A handler answers the body alone. Every handler expression is evaluated before any binding of its `with` installs, so the handlers in effect around the `with` answer what it performs.

A handler runs on behalf of the code that installs it, so installing one demands
what it performs: every effect its methods declare, a method's `with _` read at
the handler's type as a call reads it, and `E` itself where the block ends in
`..forward` (see
[Operations a Handler Leaves Out](#operations-a-handler-leaves-out)). Bindings
on one `with` install in source order, each inside the ones before it, so a binding's handler
also holds the effects the earlier bindings install.

`with ... do` is an expression. Its value is the body's, as a block's is:

<!-- {"fixture":"spec_effects_install.wado"} -->

```wado
let id = with Random => &mut rng do { Uuid::v4() };
assert id.to_string() == "00000000-0000-4000-8000-000000000000";
```

The body holds every effect its `with` installs. It may perform them and call functions that declare them, without the enclosing function declaring them:

<!-- {"fixture":"spec_effects_install.wado"} -->

```wado
fn use_both() -> i32 with (A, B) { return A::a() + B::b(); }

fn mocked() -> i32 {                        // declares neither A nor B
    let mut a = Both {};
    let mut b = Both {};
    return with A => &mut a, B => &mut b do { use_both() };
}

test "the body holds what its `with` installs" {
    assert mocked() == 3;
}
```

A `with ... do` as a closure's body needs parentheses or a block (see [Closures](./spec-functions.md#closures)).

### Handler Scope

A handler is installed for the dynamic extent of its body. Every operation performed from the body reaches it, at any call depth. It stays installed until control leaves the body, by reaching the end or by a `return`, `break` or `continue` that jumps out, and then the handler that was there before answers again. A value that a `return` or `break` carries out is computed while the handler is still installed. A `break` to a label inside the body does not leave it.

An operation reaches the innermost handler installed for its own effect. An inner `with` for the same effect takes over until its body ends:

<!-- {"fixture":"spec_effects_handler_scope.wado"} -->

```wado
with Counter => &outer do {
    with Counter => &inner do {
        assert Counter::next() == 2;     // inner
    }
    assert Counter::next() == 1;         // outer
}
```

Bindings on one `with` line install in source order, so a later binding for an effect sits inside an earlier one for the same effect. The later one answers, and the earlier one is the next handler out.

A handler answers only the task that installed it. While its body waits, the instance may run another task, such as a second request to a service. That task finds none of the first one's handlers, and its own never answer the first.

A `with` in a global initializer covers that initializer and nothing after it.

### Bundled Handlers

A binding without `E =>` installs its handler for every effect its type implements:

<!-- {"fixture":"spec_effects_bundled.wado"} -->

```wado
with &mut cm do { assert Counter::tick() == 1; }                               // every effect `cm`'s type implements
with &mut cm, Stdout => &mut stdout do { Stdout::write(Greeting::hello()); }   // mixed with explicit bindings
assert cm.count == 2 && stdout.lines == ["hello"];
```

A type implementing several instances of one generic effect is installed for each of them. The handler expression is evaluated once, and every effect it is installed for shares that one value, so state that one operation changes is seen by the others.

A bundled binding whose type implements no effect is a compile error. So is one whose type has no declaration to find impls on: a type parameter, an associated type projection, a function type.

### Handler State

A handler is a value like any other. `with E => &mut h do` hands the handler a reference to `h`, so what its `&mut self` methods change is in `h` once the block ends. A handler written by value is a copy, and its changes end with the block. An affine one is given to the `with`, as `with E => move h do` (see [Drop](./spec-affine.md#drop)).

<!-- {"fixture":"spec_effects_handler_scope.wado"} -->

```wado
let mut c = CounterState { value: 0 };
with Counter => &mut c do {
    Counter::next();
    Counter::next();
}
assert c.value == 2;
```

### Where a Handler Method Runs

A handler method for `E` runs with its own installation set aside, so `E`'s operations inside it reach the next handler out. That is how a handler delegates, to an outer handler or to the host, without recursing into itself. A method that delegates declares `with E`.

<!-- {"fixture":"spec_effects_handler_delegates.wado"} -->

```wado
use { Random } from "wasi:random";

struct Counting {
    calls: i32,
}

impl Random for Counting {
    fn get_random_bytes(&mut self, max_len: u64) -> ByteList with Random {
        self.calls += 1;
        resume Random::get_random_bytes(max_len)   // the next handler out: the host
    }
    ..forward
}

test {
    let mut counting = Counting { calls: 0 };
    with Random => &mut counting do {
        assert Random::get_random_bytes(4).len() == 4;
    }
    assert counting.calls == 1;
}
```

Any other effect the method performs is answered by whatever handles that effect at the operation's call.

### Operations a Handler Leaves Out

An `impl E for T` need not implement every operation. An operation it leaves out is decided by the block's rest clause:

- `..forward` sends it to the next handler out. It behaves as `fn op(args) { resume E::op(args) }` would.
- `..trap` traps if it is dispatched, even where the interface gives it a default. A mock that says an operation must not be called means it.
- With no rest clause, the interface's [default implementation](#default-implementations) answers it, and it traps where there is none.

The rest clause is the block's last item, and a block may hold nothing else. A bare `..` is a syntax error. Forwarding where trapping was meant, or the reverse, fails silently, so the choice is written out. `forward` and `trap` are [contextual keywords](./spec-lexical.md#contextual-keywords).

<!-- {"fixture":"spec_effects_rest_clause.wado"} -->

```wado
struct Filter { min: i32 }

impl Log for Filter {                      // a layer: decorate one operation
    fn enabled(&self, level: i32) -> bool with Log {
        resume level >= self.min && Log::enabled(level)
    }
    ..forward                              // everything else → the outer `Log`
}

impl TcpSocket for MinimalTcp {            // a mock: anything unexpected traps
    fn create(&self, family: IpAddressFamily) -> Result<TcpSocket, ErrorCode> with TcpSocket {
        resume Result::Ok(mock_socket())
    }
    fn drop(&self, this: TcpSocket) {      // a drop is an operation too
        (move this).drop();
        resume ()
    }
    ..trap
}

impl Log for Passthrough {                 // implements nothing, forwards all
    ..forward
}

test {
    let mut base = Base {};
    with Log => &mut base do {
        with Log => &Filter { min: 2 } do {
            assert !Log::enabled(1) && Log::enabled(2);
            Log::emit("forwarded");
        }
        with Log => &Passthrough {} do {
            assert Log::enabled(1);
        }
    }
    assert base.lines == ["forwarded"];
    with TcpSocket => &MinimalTcp {} do {
        assert TcpSocket::create(IpAddressFamily::Ipv4) matches { Ok(_) };
    }
}

#[expect_trap]
test "`..trap` traps on an operation the mock leaves out" {
    with TcpSocket => &MinimalTcp {} do {
        let socket = TcpSocket::create(IpAddressFamily::Ipv4).unwrap();
        socket.get_is_listening();
    }
}
```

### With No Handler Installed

An operation with no handler installed for it is answered by:

- the host, for an operation of a host-backed interface or a resource;
- the operation's default implementation, where the interface declares one;
- otherwise nothing, and the operation traps.

The world's imports thus act as the outermost handler. A `..forward` from the outermost handler reaches the same place.

How a handler answers an async operation is in [Handling an Async Operation](./spec-components.md#handling-an-async-operation).

Rationale: [WEP: Effect Handler](./wep-2026-04-11-effect-handler.md).
