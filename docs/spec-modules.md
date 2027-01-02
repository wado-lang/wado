# Module System

A module is one Wado file. Its declarations reach as far as their visibility
says, and it names other modules to import and re-export their names. The
import syntax follows ES modules (`use { x } from "module"`), since JavaScript
is a primary host for Wado.

## Visibility

Visibility has two orthogonal axes: a Wado scope ladder (`internal` / `pub`)
and a CM-surface flag (`export`).

| Keyword    | Axis    | Reach                                             |
| ---------- | ------- | ------------------------------------------------- |
| (none)     | scope   | The defining file (private)                       |
| `internal` | scope   | Other files in the same package                   |
| `pub`      | scope   | Other Wado packages — the library API             |
| `export`   | CM flag | Also lowered at the CM boundary; CM-representable |

`pub` is the library boundary (Wado-native, so generics, closures, and traits
may cross it). `export` is the Component Model boundary and is additive:
`export ⟹ pub`, and an `export`ed signature must be CM-representable, checked at
the definition site. Every type it names needs a Component Model counterpart in
[Type Mapping at Component Boundaries](./spec-components.md#type-mapping-at-component-boundaries),
so a closure-typed parameter of an `export fn` is a compile error.

`internal` combines with neither `pub` nor `export`; writing both is a compile
error. `pub export` is accepted and means `export`.

`export` marks a `fn`, a `use`, or a type declaration (`struct`, `enum`,
`variant`, `flags`, `type`). On any other item it is a compile error:

- A `global` and a `trait` have no Component Model counterpart.
- An `impl` has none either, because a method has no boundary.
- A `world` declares what a component exports, and an `interface` is exported
  by a world that names it.
- A guest-backed `resource` does not cross a component boundary
  ([Components](./spec-components.md#backed-handles)).
- A `test` is reached by `wado test` alone.

`async` marks an `export fn` only. An `impl` and a `test` take no visibility:
each member of an `impl` states its own.

<!-- {"fixture":"spec_modules_visibility.wado"} -->

```wado
// Private to this file (default)
fn helper() -> i32 { return 1; }

// Package-internal - accessible from other files in this package
internal fn build_ast() -> List<String> { return ["doc"]; }

// Library API - accessible from other Wado packages (Wado-native)
pub fn map<T, U>(f: fn(T) -> U, xs: List<T>) -> List<U> { return xs.into_iter().map(f).collect(); }

// Library API + CM boundary export
export fn run() { }

test {
    assert helper() == 1 && build_ast().len() == 1;
    assert map(|x: i32| x * 2, [1, 2]) == [2, 4];
}
```

| Declaration         | Same file | Same package | Other Wado packages | CM boundary |
| ------------------- | --------- | ------------ | ------------------- | ----------- |
| `fn foo()`          | Yes       | No           | No                  | No          |
| `internal fn foo()` | Yes       | Yes          | No                  | No          |
| `pub fn foo()`      | Yes       | Yes          | Yes                 | No          |
| `export fn foo()`   | Yes       | Yes          | Yes                 | Yes         |

A `pub`-only item reaches a Wado consumer of the package's source. It does not
reach a consumer of a registry package, which is a prebuilt component, and
whether it will is undecided
([Registries](./spec-packages.md#registries)). A non-Wado CM consumer sees
`export` items only.

`pub` is absolute. No enclosing module narrows an item, so there is no
`pub(crate)` / `pub(super)` family. A reach narrower than the package lists the
modules it admits instead ([Path-Scoped Reach](#path-scoped-reach)).

The ladder applies to top-level items, struct fields, and `impl` members
(methods, associated constants); reaching one beyond its rung is a compile
error. `export` on a member is an error, because a method has no CM boundary.
Only an _inherent_ member has a ladder; a trait impl's members reach as far as
the trait.

<!-- {"fixture":"spec_modules_visibility.wado"} -->

```wado
impl Config {
    fn parse_raw() -> i32 { return 1; }         // this file only
    internal fn reload() -> i32 { return 2; }   // other files in this package
    pub fn get() -> i32 { return 3; }           // other packages
}

test {
    assert Config::parse_raw() + Config::reload() + Config::get() == 6;
}
```

`internal` reaches the files of one package, as
[The Modules of a Package](./spec-packages.md#the-modules-of-a-package) lists
them.

### Path-Scoped Reach

`internal` takes an optional list of paths. An item declared
`internal("./a.wado", "./g4/**")` reaches the file that declares it and the
modules of its package those paths match, and no other module. Its rung sits
between the file and the package.

A reach is a set of modules. The rules below are functions on such sets, over
the modules that `Modules` names:

<!-- {"source":"./rules/visibility.wado"} -->

```wado
/// Modules enough to tell every reach apart. `Lib`, `A`, `B` and `C` are files
/// of one package, and `Other` is in another. Two files a path names show a
/// reach neither holds of the other, and `C`, which none names, keeps the two
/// together from being the package.
pub flags Modules {
    Lib,
    A,
    B,
    C,
    Other,
}

/// What a declaration, or a `use`, writes before itself.
pub variant Modifier {
    Private,
    /// `internal("./a.wado", …)`, by the modules its paths match.
    InternalTo(Modules),
    Internal,
    Pub,
    Export,
}

pub fn package_of(module: Modules) -> Modules {
    if module == Modules::Other {
        return Modules::Other;
    }
    return Modules::Lib | Modules::A | Modules::B | Modules::C;
}

/// The modules a declaration in `home` reaches.
pub fn reach(home: Modules, written: Modifier) -> Modules {
    return match written {
        _::Private => home,
        InternalTo(named) => home | named & package_of(home),
        _::Internal => package_of(home),
        _::Pub | _::Export => Modules::all(),
    };
}
```

<!-- {"fixture":"sub/internal_path_scope_lib.wado"} -->

```wado
internal("../internal_path_scope.wado", "../internal_path_scope_*_err.wado")
fn shared() -> Holder { return Holder { value: 1 }; }

internal struct Holder {
    internal("../internal_path_scope.wado") value: i32,
}
```

A path is relative to the file it is written in, as a `use` path is, and must
start with `./` or `../`. Those leading components name the directory it starts
from, and the rest is a [path pattern](./spec-path-patterns.md) matched
below it: `*` stays inside a component, `**` spans directories, and a `..` after
the first other component is an error. A path that climbs out of the package
root is an error too, since an `internal` item never leaves its package. So is
one holding more than four names after its first `**`, since comparing two
reaches costs time exponential in them. A module that is no file of a package,
such as a generated one, takes no paths.

A path matches against every module the package could hold, not against the
files a compile loads, so a reach is a set of paths, whatever their extension,
since a `use` reads any file as Wado source. One reach lies within another when
every path the first admits, the second admits too. That is how
every rule below compares two reaches, and so no answer changes when a file is
added. `core:` and `wasi:` modules follow the same rule, by their paths inside
the standard library.

A path holding no `*` names one file, and one that names no file draws a
warning: it can only be a misspelling. A pattern that matches nothing is not
diagnosed, since a later file may match it. `wado query reach` lists such
patterns.

#### Module Bounds

`#![internal("<path>", …)]` bounds every item of its module, a `use` that
re-exports included. A `pub` or `export` in a bounded module is an error, since
it claims a reach the bound never gives:

<!-- {"source":"./rules/visibility.wado"} -->

```wado
/// The same in a module whose `#![internal(…)]` names `bound`, or `null` where
/// the modifier is an error there.
pub fn bounded_reach(home: Modules, written: Modifier, bound: Modules) -> Option<Modules> {
    if written matches { _::Pub | _::Export } {
        return null;
    }
    return Option::Some(reach(home, written) & reach(home, Modifier::InternalTo(bound)));
}
```

A module writes one bound; a second is an error.

<!-- {"fixture":"sub/internal_module_bound_lib.wado"} -->

```wado
#![internal("../internal_module_bound*.wado")]

internal fn bounded() -> i32 { return 1; }
```

A reach that, its bound applied, admits no module but its own file draws a
warning: the item is private in all but name.

### Signature Reach

An item's signature may not name a declaration that reaches less far than the
item itself. Naming one is a compile error at the reference. A caller that
reaches the item has to be able to write the types it names, and a `pub fn`
returning a file-private struct hands back a value whose type no caller can
write.

<!-- {"fixture":"spec_modules_signature_reach.wado"} -->

```wado
struct Hidden { n: i32 }

pub fn make() -> Hidden { return Hidden { n: 0 }; }   // ERROR: widen `Hidden`, or narrow `make`
```

The rule holds at every rung, and `may_name` is the whole of it:

<!-- {"source":"./rules/visibility.wado"} -->

```wado
/// Whether what reaches `by` may name what reaches `named`: no module may
/// reach the one and not the other.
///
/// A signature names a type with the reach of its item. A `use` names an item
/// with the reach its own modifier gives in its module, so an import that
/// re-exports nothing names it from that module alone.
pub fn may_name(by: Modules, named: Modules) -> bool {
    return by & named == by;
}
```

Whether the type crosses the CM boundary is a separate question, answered at
the definition site.

A member reaches no further than what encloses it, whatever its own modifier
says:

<!-- {"source":"./rules/visibility.wado"} -->

```wado
/// A member reaches the modules that both it and what encloses it reach.
pub fn member_reach(enclosing: Modules, member: Modules) -> Modules {
    return enclosing & member;
}
```

A struct field reaches no further than its struct. An impl's member
reaches no further than the impl's head, and a trait impl's no further than the
trait either: a caller has to be able to write the head to name the member.
This cap is the member's reach for access as well as for its signature, so a
`pub` field of a file-private struct is file-private. So `impl Add for Local` on
a file-private `Local` gives its `add` that same reach, and `add` may then name
`Local` freely. An impl's own bounds count as part of
its head: a type that cannot name `T`'s bound cannot satisfy it, so
`impl<T: Local> Add for T` confines `add` the same way.

A declared reach is a claim, so a bound on one is checked instead of narrowing
it. `pub fn f<T: Local>()` and `pub trait F<T: Local>` are errors, because no
caller can supply the `T` they ask for.

A type parameter, `Self`, and an associated-type projection (`Self::Output`,
`I::Item`) are binders rather than declarations, so they carry no reach of their
own and are not checked.

The signature is everything the caller has to be able to write or read back, not
just the parameters and the return type. A type parameter's default is
instantiated at the call, an impl's associated type comes back through
`Self::Out`, and a resource's parent carries the methods it inherits, so all
three obey the rule.

A bound obeys the rule too, so naming a less visible trait in one is the same
error. Rust's sealed-trait pattern seals a trait by giving it a supertrait that
implementors cannot reach, and that is exactly what this forbids. Wado has no
equivalent. If sealing is wanted, it gets a keyword that says so.

### Re-export Visibility

A `use` declaration carrying a visibility modifier re-exports the imported names
as members of the importing module, at the modifier's reach:

| Form                                 | Re-exported reach                           |
| ------------------------------------ | ------------------------------------------- |
| `pub use { x } from "M"`             | `x` joins this module's public API          |
| `internal use { x } from "M"`        | `x` is re-exported package-internal         |
| `internal("./p") use { x } from "M"` | `x` is re-exported to the modules named     |
| `use { x } from "M"`                 | file-private import; `x` is not re-exported |

Every `use` names `x` with the reach in this table, so `may_name` of
[Signature Reach](#signature-reach) decides it: `pub use { x }` requires `x` to
be `pub`, and narrowing is allowed. A `use` always reaches its own module, so
one rule refuses both an import of a name the module cannot see and a re-export
that claims more than `x` has. The error is at the `use`.

It follows that a name reached through a chain of re-exports reaches as far as
the narrowest hop in the chain.

Rationale: [WEP: Visibility — `internal` / `pub` / `export`](./wep-2026-06-25-visibility-internal-pub-export.md)
and [WEP: Path-Scoped Visibility](./wep-2026-11-29-path-scoped-visibility.md).

## Module Source Types

| Source Type                                            | Syntax                        | Example                              |
| ------------------------------------------------------ | ----------------------------- | ------------------------------------ |
| WASI standard                                          | `"wasi:<package>"`            | `"wasi:cli"`, `"wasi:filesystem"`    |
| Core library                                           | `"core:<module>"`             | `"core:cli"`, `"core:json"`          |
| [CM coordinate](./spec-packages.md#package-specifiers) | `"<ns>:<pkg>[@<ver>]"`        | `"docs:regex"`, `"docs:regex@1.0.0"` |
| [Library alias](./spec-packages.md#package-specifiers) | `"lib:<nick>"`                | `"lib:router"`, `"lib:shared"`       |
| Local file                                             | `"./<path>"` or `"../<path>"` | `"./utils.wado"`, `"../config.wado"` |
| [Remote file](#remote-modules)                         | `"https://<host>/<path>"`     | `"https://example.com/util.wado"`    |

A specifier names a package, a local file, or a remote file. It never carries
an interface segment: interfaces and their members are selected in the
`use { ... }` list (`Iface`, `Iface::{op}`). `core:` and
`wasi:` are coordinates whose namespace is bundled with the compiler, not a
separate scheme. Nested namespaces (`a:b:pkg`) follow WIT.

## Module Path Validation

Relative paths in Wado follow the gitignore / shell convention: a path that refers to a file relative to the current file must begin with `./` (next to me) or `../` (up one). A bare path (`foo/bar`, `utils.wado`) never refers to a file next to the current one. It is read as a namespace or coordinate, or handed to the host, and it is rejected wherever only a relative file path is valid. This rule holds for every path literal: module imports (`use ... from`), `#include_str` / `#include_bytes`, and Kiln input paths (`from`, `generator.inputs`, `generator.output_dir`).

A module path resolves by its form:

1. A bundled namespace, `core:` or `wasi:`, resolves to the standard library the compiler carries.
2. An open coordinate `<ns>:<pkg>`, in any other namespace, resolves to a dependency ([Package Specifiers](./spec-packages.md#package-specifiers)).
3. A library alias `lib:<nick>` resolves to a dependency ([Package Specifiers](./spec-packages.md#package-specifiers)).
4. A local path, starting `./` or `../`, resolves relative to the importing module, and [stays in its package](#paths-stay-in-their-package).
5. A URL, starting `https://`, names a [remote module](#remote-modules).
6. Any other path is an error: `invalid module path 'xxx'; use './' for local modules or 'namespace:' for library modules`. A bare name (`"router"`) is one.

The reserved namespaces are `core`, `wasi`, and `lib`. `core` and `wasi` are
bundled; `lib` is not. Every other namespace is open.

Rationale: [WEP: Package and Module Specifier Syntax](./wep-2026-06-17-package-module-syntax.md).

### Paths Stay in Their Package

A relative path in a package's module names a file of that package. One that
names a file of another package, or of none, is an error. So every package that
the code reads is declared in `wado.toml` or in an
[inline source](./spec-packages.md#inline-sources). The rule holds for every
path literal: a `use`, a Wasm asset, `#include_str` and `#include_bytes`, and
the paths of a Kiln clause, `generator.module` among them.

<!-- {"fixture":"spec_packages_path_outside_err.wado"} -->

```wado
use { o } from "./sub/spec_packages_outside/o.wado";   // error: the file lies in another package
```

A file belongs to the package of the nearest `wado.toml` in its directory or
above it, so a package nested in another one is outside it. To use another
package's file, declare the package as a dependency and name
[a file it exports](./spec-packages.md#exported-files).

A module in no package has no package to leave, so its paths may name any file.
A [single-file dependency](./spec-packages.md#path-sources) is a package with no
manifest, so its paths may name only files in no package.

## Remote Modules

A `use` may name a file by its URL. The file is fetched when the program is
built, and from then on it is read as a local file would be.

<!-- {"fixture": "remote_import.wado"} -->

```wado
use { greet } from "https://example.com/lib/greet.wado"
    with { integrity: "sha256:9ceb5c048c24f2a36440cdcb5c7bcd48e52bd119028e88a0e38b5580b583d9c8" };

test "a remote module and the one beside it load" {
    assert greet("wado") == "hello, wado!";
}
```

The URL starts `https://`. A plain `http://` URL is an error unless its host is
`localhost`, `127.0.0.1` or `[::1]`, since anything between this machine and
another could change the bytes. A redirect is held to the same rule, and to
two more, since a server could otherwise send the build where its own URL
could not have named:

- A redirect never leaves `https://`.
- A redirect never crosses between the internet and this network: this
  machine, or any other address that is not
  [public](./spec-worlds.md#the-network-a-program-reaches). A host whose name
  resolves to any such address is on this network, and one this machine cannot
  resolve is on the internet.

Every remote file is pinned to the SHA-256 digest of its content. The pin comes
from one of two places:

1. The `use` writes it as `integrity: "sha256:<64 lowercase hex digits>"`.
2. The `wado.lock` of the package that builds the program records it
   ([Remote Pins](./spec-packages.md#remote-pins)).

A file in no package has no `wado.lock`, so its `use` must write the pin. The
error for a missing pin names the digest to write. A file whose content hashes
to anything other than its pin is an error, and so is `integrity` on an import
of a local file. Where several `use`s pin one URL, each is held to its own pin.

A URL names a [Wasm asset](#wasm-module-and-component-imports) the same way,
pinned by the same rules.

A remote module reaches no local file. A `./` or `../` path inside it, whether
in a `use` or an `#include_*`, names the URL beside the module, resolved as
[RFC 3986](https://www.rfc-editor.org/rfc/rfc3986#section-5) resolves a
reference: an empty segment in the module's path stays. No `use` names an
included file, so only `wado.lock` pins it, and a file in no package cannot
import a remote module that includes one.

## Symbol Notation

Docs, `wado query`, and diagnostics write a symbol as `MODULE#SYMBOL`. `MODULE` is the import specifier verbatim, so any module a `use` can import can be named. `SYMBOL` uses Wado's own operators, so its kind is visible from the separator:

| Symbol kind                                       | Written            |
| ------------------------------------------------- | ------------------ |
| Free function or global                           | `name`             |
| Associated constant, static function, nested item | `Type::name`       |
| Instance method                                   | `Type.name`        |
| Trait-impl member                                 | `Type^Trait::name` |

```
core:json#to_string                        # free function / global
core:collections#TreeMap::new              # associated const / static fn
core:collections#TreeMap.get               # instance method
core:collections#TreeMap<String, i32>.get  # generics use Wado angle brackets
core:url#Url^Display::fmt                  # trait-impl member
./utils.wado#Helper::new                   # relative path
"https://x/lib.wado#v2"#foo                # a module containing `#`
```

`MODULE` is quoted exactly when it contains `#`, which would otherwise end it.
An unquoted `MODULE` runs up to the first `#`; a quoted one runs up to its
closing quote. There is one form, which machines and prose both use.

Rationale: [WEP: Symbol Notation](./wep-2026-06-14-symbol-notation.md).

## Import Syntax

<!-- {"fixture":"spec_modules_import_syntax.wado"} -->

```wado
// ============================================
// WIT Package = Wado Module
// WIT Interface = Wado interface
// ============================================

// 1. WASI standard modules (wasi:*)
use {Stdout, Stderr} from "wasi:cli";
use {Stdout::{write_via_stream}} from "wasi:cli";

// Interface and its members together
use {Stdout, Stdout::{write_via_stream}} from "wasi:cli";

// 2. Core library (core:*)
use {println, eprintln} from "core:cli";
use {to_string, from_string} from "core:json";

// 3. Local files (relative path, extension required)
use {Helper} from "./sub/spec_modules_utils.wado";
use {Config} from "../fixtures/sub/spec_modules_config.wado";

// 4. CM coordinate (declared in wado.toml, or given an inline `with` source)
use {Regexp} from "docs:regex";

// 5. Library alias (rename / private / coordinate-less dependency)
use {Router} from "lib:router";

test {
    assert to_string(&Config { port: 80 }) == Result::Ok("{\"port\":80}");
    assert Helper { name: "h" }.name == "h";
    assert Regexp { pattern: "a+" }.pattern == "a+" && Router { routes: 2 }.routes == 2;
}
```

Implementing a trait requires naming it: `impl Trait for Type` and the bodiless
derive form `impl Trait for Type;` both need `Trait` in scope, whether declared
in the module, imported, or auto-imported from the prelude.

<!-- {"fixture":"spec_modules_impl_needs_trait.wado"} -->

```wado
use {Deserialize} from "core:serde";
use {from_string} from "core:json";

struct Config { port: i32 }

impl Deserialize for Config;          // OK

test {
    assert from_string::<Config>("{\"port\":80}").unwrap().port == 80;
}
```

<!-- {"fixture":"spec_modules_impl_trait_not_imported.wado"} -->

```wado
impl Deserialize for Config;          // error without the import
```

An import's local name must not collide with a declaration in the importing
module. The name would mean two declarations at once and nothing could say
which, so the program is rejected; an alias says which one was meant.

<!-- {"fixture":"spec_modules_import_collision.wado"} -->

```wado
use {Widget} from "./sub/spec_modules_other.wado";
pub struct Widget { mine: bool }               // error: collides with the import
```

<!-- {"fixture":"spec_modules_import_alias.wado"} -->

```wado
use {Widget as Theirs} from "./sub/spec_modules_other.wado";
pub struct Widget { mine: bool }               // OK

test {
    assert Widget { mine: true }.mine && Theirs { theirs: true }.theirs;
}
```

## Import Attributes (`with`)

A `with { ... }` clause after the specifier gives an import its attributes.
`type` says what kind of file the import reads:

<!-- {"fixture":"spec_modules_type_attribute.wado"} -->

```wado
// `type` alone reads the file as that type
use {add_one, twice} from "./sub/wasm_import_user.wasm" with { type: "wasm" };

test {
    assert add_one(1) == 2 && twice(2.0) == 4.0;
}
```

The other keys have sections of their own. The dependency source keys give a
dependency its source with no `wado.toml`
([Inline Sources](./spec-packages.md#inline-sources)). `integrity` pins a
[remote module](#remote-modules) or an inline registry source. `generator` makes
the import a [generated import](./spec-kiln.md), and `provider` satisfies a
component's guest effect
([Wasm Module and Component Imports](#wasm-module-and-component-imports)).

Any other key is an error, and so is a value of the wrong kind. Every key but
`generator` takes a string:

<!-- {"fixture":"import_attr_unknown_key_error.wado"} -->

```wado
use { println, Stdout } from "core:cli" with { tpye: "wasm", provider: 1 };
```

### How an Import Is Read

A `use` never looks at its path's extension. Its attributes decide how the file
is read:

1. With `generator`, a [Kiln generator](./spec-kiln.md) reads it. A `type`
   beside `generator` is any string, and is passed to the generator.
2. With `type` alone, which is `"wasm"` or `"wat"`, the file is read as that
   type: `"wasm"` as a Wasm binary, `"wat"` as Wasm text.
3. Otherwise it is read as Wado source.

So a `.txt` file is Wado source when the `use` says nothing else:

<!-- {"fixture": "use_reads_txt_as_wado.wado"} -->

```wado
use { greeting } from "./sub/use_reads_txt_as_wado.txt";

test "a .txt file is read as Wado source" {
    assert greeting() == "read as Wado";
}
```

The same extension is Wasm text under `type: "wat"`:

<!-- {"fixture": "use_reads_txt_as_wat.wado"} -->

```wado
use { answer } from "./sub/use_reads_txt_as_wat.txt" with { type: "wat" };

test "a .txt file under type wat is read as Wasm text" {
    assert answer() == 42;
}
```

And under `generator`, it is the generator's input, and the `use` binds against
the module the generator writes:

<!-- {"fixture": "use_reads_txt_as_kiln_input.wado"} -->

```wado
use { number } from "./sub/use_reads_txt_as_kiln_input.txt"
    with {
        generator: { module: "./sub/use_reads_txt_as_kiln_input_generator.wado" },
    };

test "a .txt file under generator is a generator's input" {
    assert number() == 7;
}
```

## Wasm Module and Component Imports

A Wasm asset is imported directly with `with { type: "wasm" | "wat" }`. Whether the file is a core module or a Component Model component is detected from its content, not declared, and either may be written as `.wasm` or `.wat`. A single `use` may pull several names (functions from a core module, interfaces from a component). The path is a `./` or `../` path, or a URL ([Remote Modules](#remote-modules)).

| Imported file | Exposes as                                                   | Call style                                                                      |
| ------------- | ------------------------------------------------------------ | ------------------------------------------------------------------------------- |
| Core module   | One free `pub fn` per function export                        | `helper(x)` — plain function                                                    |
| CM component  | Its exports and non-WASI imports ([Components](#components)) | `Iface::method(x)`, or `method(x)` if default; an import takes a `with` handler |

<!-- {"fixture":"spec_modules_wasm_imports.wado"} -->

```wado
// Core wasm / wat — exports become free functions.
use { add_one } from "./sub/wasm_import_user.wat" with { type: "wat" };
use { twice }   from "./sub/wasm_import_user.wasm" with { type: "wasm" };

// CM component — each exported interface becomes a Wado `interface`. The
// default one, named after the package, also offers its functions by bare name.
use { CmCatalog, id_string } from "./sub/cm-catalog.wasm" with { type: "wasm" };

test {
    assert add_one(41) == 42 && twice(1.5) == 3.0;
    assert CmCatalog::id_string("round trip") == id_string("round trip");
}
```

### Core Modules

Each function export becomes a free function named by its export's
`snake_case` reading: `add-one` and `addOne` are both `add_one`. A reading that
is a Wado keyword takes a trailing `_` (`use { resume_ as seven } from ...`),
unless that keyword may also be a name: `type` stays `type`. A call to it calls
that export, whatever the name: an export named like a `core:builtin` intrinsic
or like another asset's export is still its own asset's function.

An asset is embedded in the output and shares the component's memory. The
memory's first pages, as many as the asset's own memory declares at minimum,
are the asset's: they hold its data and, for a module a toolchain such as
Rust's built, its stack. The allocator's heap starts past them. An asset is
rejected at the import when it:

- is not a valid module;
- imports anything but `env.memory`;
- has more than one memory, counting the imported one, or a memory that is
  64-bit, shared, has a custom page size, or has a minimum of 2 GiB or more;
- has a `start` section;
- exports a function that re-exports an imported one;
- exports a function whose `snake_case` reading is no Wado identifier (`1st`),
  or two whose readings are one name (`a-b` and `a_b`);
- exports a function whose parameters are not `i32`, `i64`, `f32`, `f64`, or
  `v128`, or that has more than one result, or a result of any other type.

`use _ from "./x.wasm" with { type: "wasm" }` embeds an asset without binding
any name.

### Components

A component is consumed through the type it carries. No Wado declaration file
or side-car `.wit` is involved.

- A component file is one module, as the ES module integration of WebAssembly
  reads one. Its items are its exports, under the names the component gives
  them. An exported interface is named by its interface name as a string, which
  takes `as`: `use { "a:x/trip" as Trip } from "./dup.wasm"`. A module generated
  from WIT, such as `wasi:cli`, offers each of its interfaces by full name the
  same way. A full name may leave out its version where the module offers that
  interface at one version; where it offers two, the version is required.
- An exported interface becomes a Wado `interface`, also offered under its
  basename: the last label of its interface name, without the version, in
  `PascalCase` (`Trip`). It is the component's own: where two components export
  one interface name, each module declares its own interface, and a call
  through either reaches the component it was imported from.
- An interface's named types become Wado items of the corresponding kind: a
  record a `struct`, a variant a `variant`, an enum an `enum`, flags a `flags`,
  and a type alias a newtype. Each belongs to its interface, as a type an
  `interface` declares does ([Effect Definition](./spec-effects.md#effect-definition)),
  except the default interface's (below).
- A resource becomes an affine Wado `resource` of its interface, so the
  component's destructor runs where the program's handle drops
  ([Affine Types](./spec-affine.md)). Its constructor is `new`, its static
  functions are static methods, and a method takes `&self`. An `own<R>` is the
  resource `R` itself, moved where it is passed, and a `borrow<R>` is a `&R`.
- The module's names share one namespace, in three ranks: a plain-named
  export, then a function or type of the default interface (below), then an
  interface's basename. Where names of different ranks coincide, the higher
  rank keeps the name. Importing a name two items of one rank share is an
  error, and the error names each item the name could mean. A full name reaches
  an item whatever its rank. A `wasi:*` module is Wado source, so the
  interfaces it offers are the ones its own `pub use` list gives. It offers no
  type by bare name: each WASI type is declared inside its interface and named
  through it, as `SystemClock::Instant`.
- A non-WASI interface the component imports is an item of its module too,
  named by the same rules as an export. An imported interface name has one
  declaration in the whole program, so two components importing it name one
  Wado interface, and their shapes of it must agree. Naming an interface the
  component both imports and exports is an error.
- The default interface is the one named after its own package
  (`acme:geo/geo`), which is the interface a Wado library exports
  ([The Library World as a Component](./spec-packages.md#the-library-world-as-a-component)).
  Each of its functions is also a free function of the module, named as a core
  module's export is ([Core Modules](#core-modules)), and each of its types an
  item of the module, imported by bare name. So a `use` of a library reads the
  same whether its source is Wado code or a component. Any other
  interface, an imported one included, is reached only through its name.
- A function the component's world exports directly becomes a free function,
  imported by bare name.
- An `async func` becomes an `async fn` returning `AsyncCall<T>`
  ([Async Imports](./spec-components.md#async-imports)).
- Values lower and lift per
  [Type Mapping at Component Boundaries](./spec-components.md#type-mapping-at-component-boundaries).
  A `stream<T>` or `future<T>` value is the readable end; the writable end stays
  with whoever created the pair.

> Not yet implemented: an interface offered at two versions, a `wasi:*` type
> declared inside its interface, and one declaration per imported interface
> name ([WEP](./wep-2026-10-22-component-export-names.md)).

The dependency is statically composed into the output, so the result is one
self-contained component that runs standalone.

An imported interface is not an effect by construction, and neither is a
resource it declares. Calling into a component requires the effects its own
host imports map to (`wasi:clocks/monotonic-clock` requires `MonotonicClock`),
and a component that
imports nothing from the host requires no effect. A component that imports an
interface no host provides (a guest effect) makes that interface an effect its
caller must handle. The handler installed where the caller calls into the
component answers each call the component makes to the interface, while the
component is still running:

<!-- {"fixture":"spec_modules_guest_effect_handler.wado"} -->

```wado
use { Hlc, Highlight } from "./sub/hlc.wasm" with { type: "wasm" };

struct Tag {}

impl Highlight for Tag {
    fn highlight(&mut self, code: String, lang: String) -> String {
        resume `${lang}:${code}`
    }
}

test {
    let mut tag = Tag {};
    with Highlight => &mut tag do {
        assert Hlc::wrap("x", "wado").text == "[wado:x]";
    }
}
```

`with { provider: "./impl.wado" }` supplies the interface instead: the named
Wado file is compiled into a component that exports the interface, bound
by operation name, and composed in, so the caller needs no handler. A `provider`
on a component that imports no guest effect is an error. So is one that does not
export every operation of the interface with the signature the component
imports. An operation's default body does not fill a gap here, because the
interface the component imports carries none.

<!-- {"fixture":"spec_modules_provider.wado"} -->

```wado
use { Hlc } from "./sub/hlc.wasm" with { type: "wasm", provider: "./sub/hl_ext.wado" };

test {
    assert Hlc::wrap("x", "wado").text == "[wado:x]";
}
```

Rationale: [WEP: Wasm Module Import](./wep-2026-01-10-wasm-import.md),
[WEP: Wasm CM Component Import](./wep-2026-06-26-wasm-cm-component-import.md) and
[WEP: Effect Reconstruction from CM Component Imports](./wep-2026-07-15-cm-import-effect-reconstruction.md).

## Namespace Import

`use name from "..."`, without braces, imports a whole module as a namespace:

<!-- {"fixture":"spec_modules_namespace_import.wado"} -->

```wado
// Import a module as a namespace
use utils from "./sub/spec_modules_utils.wado";

test {
    assert utils::helper_function() == 42;   // not utils["helper_function"], as it's analyzed at compile time
}
```

A namespace import binds one name, the namespace. The source module's pub symbols are reached through the `ns::` prefix and are not imported under their bare names, so `distance(p1, p2)` below is an unknown function:

<!-- {"fixture":"spec_modules_namespace_members.wado"} -->

```wado
use geo from "./sub/spec_modules_geo.wado";

trait Show {
    fn show(&self) -> String;
}

struct Local {}

test {
    let [p1, p2] = [geo::Point { x: 0.0, y: 0.0 }, geo::Point { x: 3.0, y: 4.0 }];

    // Functions
    assert geo::distance(p1, p2) == 5.0;

    // Types (structs, enums, variants)
    let p: geo::Point = geo::Point::origin();
    let c = geo::Color::Red;
    let s = geo::Shape::Circle(3.14);
    assert p.x == 0.0 && c == geo::Color::Red && s matches { Circle(_) };
}

// Traits and types in an `impl` header, on either side
impl geo::Show for Local { fn show(&self) -> String { return "local"; } }
impl Show for geo::Tag { fn show(&self) -> String { return self.name; } }

test {
    assert Local {}.show() == "local" && geo::Tag { name: "tag" }.show() == "tag";
}
```

A trait bound names a trait through a namespace the same way:

<!-- {"fixture":"spec_modules_namespace_bound.wado"} -->

```wado
// A bound names a trait through a namespace import, as an `impl` header does.
use geo from "./sub/spec_modules_geo.wado";

struct Local {}

impl geo::Show for Local {
    fn show(&self) -> String {
        return "local";
    }
}

fn shown<T: geo::Show>(t: &T) -> String with _ {
    return t.show();
}

struct Shelf<T: geo::Show + Eq> {
    item: T,
}

test {
    assert shown(&Local {}) == "local";
    let shelf = Shelf { item: Local {} };
    assert shown(&shelf.item) == "local";
}
```

Only the members visible at the import site are reachable through a namespace:
its `pub` items, and its `internal` items when it is in the same package.

A qualified head names the namespace's declaration even where the importing
module declares one of its own by that name.

The namespace belongs to the importing file alone. It names a module, not an
item, so it [cannot be re-exported](#re-exports-pub-use); re-export the members
by name instead.

## Import Rules

- Named imports use curly braces: `use {x, y} from "..."`
- Namespace imports omit curly braces: `use name from "..."`
- `use _ from "..."` loads a module and binds no name
- Wildcards prohibited: `use {*} from "..."` is not allowed
- No `use * as name` and no default imports
- All imports must be explicit, except [the prelude](#the-prelude) and the [`builtin` namespace](#the-builtin-namespace)
- `Effect::{op1, op2}` imports an effect's operations ([Importing Effect Operations](./spec-effects.md#importing-effect-operations))

<!-- {"fixture":"spec_modules_import_rules.wado"} -->

```wado
// Valid patterns
use {println, eprintln} from "core:cli";        // Named import
use {Stdout, Stdout::{write_via_stream}} from "wasi:cli";
use utils from "./sub/spec_modules_utils.wado";  // Namespace import

test {
    assert utils::helper_function() == 42;
}
```

A wildcard is prohibited, with or without braces:

<!-- {"fixture":"spec_modules_import_wildcard.wado"} -->

```wado
use * from "core:cli";           // Wildcard not allowed
```

<!-- {"fixture":"spec_modules_import_wildcard_braces.wado"} -->

```wado
use {*} from "core:cli";         // Wildcard not allowed
```

Without braces, `use println from "core:cli"` is a namespace import named `println`, so the function is `println::println`.

### Circular Imports

Modules may import each other, directly or through others:

<!-- {"fixture":"spec_modules_circular_import.wado"} -->

```wado
use { Folder } from "./sub/spec_modules_folder.wado";

pub variant Entry {
    File(i32),
    Folder(Folder),
}

test {
    let inner = Folder { entries: [Entry::File(2), Entry::File(3)] };
    let outer = Folder { entries: [Entry::File(1), Entry::Folder(inner)] };
    assert outer.size() == 6;
}
```

<!-- {"fixture":"sub/spec_modules_folder.wado"} -->

```wado
use { Entry } from "../spec_modules_circular_import.wado";

pub struct Folder {
    pub entries: List<Entry>,
}

impl Folder {
    pub fn size(&self) -> i32 {
        let mut total = 0;
        for let entry of &self.entries {
            total += match &entry {
                File(size) => size,
                Folder(folder) => folder.size(),
            };
        }
        return total;
    }
}
```

An import only makes names visible, so no module comes first. What may not be
circular is what the names stand for:
[global initializers](./spec-expressions.md#initialization-order) and
[re-exports](#re-exports-pub-use).

A package that wants its modules in layers states which modules may use an item,
with [path-scoped reach](#path-scoped-reach).

## Renaming Imports

`as` binds an imported name under a local one, for an item and an effect
operation alike:

<!-- {"fixture":"spec_modules_import_rename.wado"} -->

```wado
use {to_string as json_string} from "core:json";
use {Stderr::{write_via_stream as stderr_write}} from "wasi:cli";

test {
    assert json_string(&42) == Result::Ok("42");
}
```

## Re-exports (`pub use`)

A re-export makes an imported name a member of the importing module. A facade
uses this to publish a package's API under its entry module's own names, so
consumers never name the files behind it:

<!-- {"fixture":"sub/spec_modules_trig.wado"} -->

```wado
// math/internal/trig.wado
pub fn sin(x: f64) -> f64 { return f64::sin(x); }
pub fn cos(x: f64) -> f64 { return f64::cos(x); }

test {
    assert sin(0.0) == 0.0 && cos(0.0) == 1.0;
}
```

<!-- {"fixture":"sub/spec_modules_math.wado"} -->

```wado
// math/mod.wado - re-export from internal modules
pub use {sin, cos} from "./spec_modules_trig.wado";
pub use {sin as sine} from "./spec_modules_trig.wado";  // with rename

test {
    assert sine(0.5) == sin(0.5);
}
```

<!-- {"fixture":"spec_modules_reexport.wado"} -->

```wado
// user code - import from the facade (a "math" dependency declared in wado.toml)
use {sin, cos, sine} from "lib:math";

test {
    assert sine(1.0) == sin(1.0) && cos(0.0) == 1.0;
}
```

Re-export rules:

- `pub use` and `internal use` re-export at their modifier's reach, never
  further than the symbol they name (see [Re-export visibility](#re-export-visibility))
- A re-exported name is the item it names, not a copy: a re-exported type is the
  same type, and a re-exported effect the same effect
- Re-export chains are resolved transparently (A re-exports from B, B re-exports from C)
- A chain of re-exports that comes back to itself names no item, and is a compile error. Two modules may re-export different items of each other
- Only named items can be re-exported. A namespace (`pub use utils from "..."`) and a nameless import (`pub use _ from "..."`) are compile errors.
- `export use` names types only, and publishes each one in the importing
  package's Component Model interface
  ([Published Types](./spec-components.md#published-types)). Naming anything
  else is a compile error

Rationale: [WEP: Re-export Syntax (`pub use`)](./wep-2026-01-25-pub-use-reexport.md).

## The Prelude

The prelude (`core:prelude`) is imported into every module automatically, so
its names need no `use`.
[Prelude Types](./spec-types.md#prelude-types) lists the types it provides, and
[`#![no_prelude]`](./spec-attributes.md#no_prelude) turns the import off for one
module.

The prelude's names are what `core:prelude` exports: its own `pub`
declarations and its `pub use` re-exports. A name that one of its
implementation modules declares without `core:prelude` re-exporting it is not a
prelude name and needs an import.

A module may not declare a type with a prelude type's name (`struct Option` is
an error), unless it carries `#![no_prelude]`. The builtin type names (`i32`,
`bool`, ...) stay reserved there too.

## The `builtin` Namespace

`builtin::name` names the declaration `name` in `core:builtin`, the module of
the compiler's intrinsics, in every module and with no `use`:
`builtin::black_box` ([Optimization Barrier](./spec-control-flow.md#optimization-barrier))
and `builtin::cold_path` ([Branch Hints](./spec-control-flow.md#branch-hints))
among them. The prefix reaches no more than an import would: a declaration of `core:builtin`
that is not visible to the calling module is an error to name.

The prefix has that one meaning, so a module can neither declare nor import the
name `builtin`: an item, a type parameter, an import's alias and a namespace
import are each an error under it. A local binding heads no path and may take
the name, and so may a [member](./spec-lexical.md#keywords).
