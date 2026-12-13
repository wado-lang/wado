# Packages

A package is a set of modules that is built, versioned and depended on as one
unit. This chapter covers which modules make up a package, the manifest that
describes it, the dependencies it declares, and what it offers the packages that
depend on it.

## The Modules of a Package

A package bounds how far `internal` reaches
([Visibility](./spec-modules.md#visibility)) and which impls it may write
([Package Boundary](./spec-traits.md#package-boundary)). A program's modules
fall into packages this way:

- A local module is in the package of the nearest `wado.toml` above it, whose
  directory is the package root. The search stops at a `wado-workspace.toml`
  ([Workspaces](#workspaces)), so a module under a workspace that no package
  holds is in none, whatever lies above the workspace.
- The entry module, the local modules in its package, and the Wasm assets
  those modules import form the package being compiled. Any other package a
  local module is in is another package, as a dependency is.
- The modules in no package share one scope, as a package does, and an entry
  in no package is in that scope.
- Each dependency is a package. A relative import inside a dependency stays in
  that dependency's package.
- `core:*`, which is one package, and `wasi:*`, which is another. A test of
  the standard library is an entry module in its `core` directory, and it
  joins `core:*`'s package together with its local modules, so it reaches
  their `internal` items.
- A [generated module](./spec-kiln.md) belongs to the package of the
  module that imports it.

## The Manifest

A package's manifest is the file `wado.toml` in its root directory. Every path
the manifest holds is relative to that directory. This is the manifest of
`package-gale-highlight-wado`:

```toml
[package]
name = "gale-highlight-wado"
description = "Syntax highlighter for the Wado language, built on Gale"
repository-directory = "package-gale-highlight-wado"
lib = "src/lib.wado"
# version / repository / namespace / license / authors inherited from [workspace.package]

[world]
"wasi:cli/command" = "src/main.wado"

# gale is used in two roles: the Kiln generator that turns `wado-lang:wado`'s
# grammar into a parser at build time, and the `gale-highlight` runtime lib
# (`run_cli`).
[build-dependencies]
"wado-lang:gale" = { path = "../package-gale" }

[dependencies]
"wado-lang:gale" = { path = "../package-gale" }
"wado-lang:wado" = { path = "../package-wado" }

[test]
# `build/` holds Kiln intermediates; not source (see package-gale's note).
exclude = ["build/**"]
```

The manifest holds these tables:

| Table                  | Holds                                                | Specified in                                            |
| ---------------------- | ---------------------------------------------------- | ------------------------------------------------------- |
| `[package]`            | The package's identity and metadata, and its library | [`[package]`](#package)                                 |
| `[world]`              | The hosted worlds the package targets                | [Selecting a World](./spec-worlds.md#selecting-a-world) |
| `[dependencies]`       | The packages its code imports                        | [Dependencies](#dependencies)                           |
| `[dev-dependencies]`   | The packages only its development needs              | [Dependencies](#dependencies)                           |
| `[build-dependencies]` | The Kiln generators its imports run                  | [Kiln Generators](./spec-kiln.md#manifest)              |
| `[registries]`         | Names for the registries its dependencies come from  | [Registries](#registries)                               |
| `[test]`               | Which files `wado test` discovers                    | [Test Discovery](./spec-testing.md#test-discovery)      |
| `[format]`             | Which files `wado format` discovers                  | [Wado Formatter](./formatter.md)                        |

A key the manifest does not define draws a warning and is ignored. This holds at
the top level, in `[package]`, in `[workspace.package]`, and in the table form of
a `[world]` entry. A misspelled key is reported, and the build goes on. Every
other mistake in a manifest is an error. `[workspace]` is one: it belongs in a
`wado-workspace.toml` ([Workspaces](#workspaces)), and the error says so.

```toml
[package]
namespace = "acme"
name = "geo"
version = "0.2.0"
descripton = "Plane geometry"   # warning: unknown field "descripton" in [package] (ignored)
```

A file with no `wado.toml` above it is compiled on its own. It can still name a
dependency, through an inline source on the `use`
([Inline Sources](#inline-sources)).

## `[package]`

`[package]` names the package and describes it.

```toml
[package]
namespace = "acme"
name = "geo"
version = "0.2.0"
lib = "src/lib.wado"
description = "Plane geometry"
homepage = "https://geo.acme.example"
repository = "https://github.com/acme/tools"
repository-directory = "packages/geo"
documentation = "https://docs.acme.example/geo"
license = "MIT OR Apache-2.0"
authors = ["Alice <alice@acme.example>"]
wado-version = ">=0.5"
```

| Field                  | Type     | Required | Meaning                                                                     |
| ---------------------- | -------- | -------- | --------------------------------------------------------------------------- |
| `name`                 | string   | yes      | The package's name                                                          |
| `version`              | string   | yes      | The package's version, in semantic versioning (`0.2.0`)                     |
| `namespace`            | string   | yes      | The organization or person the package belongs to                           |
| `lib`                  | string   | no       | The entry module of the package's library world                             |
| `exports`              | string[] | no       | Further files other packages may import ([Exported Files](#exported-files)) |
| `description`          | string   | no       | A short summary                                                             |
| `homepage`             | string   | no       | The home page URL; `repository` when absent                                 |
| `repository`           | string   | no       | The source repository URL, without a subdirectory                           |
| `repository-directory` | string   | no       | The package's directory inside `repository`                                 |
| `documentation`        | string   | no       | The documentation URL; `repository` when absent                             |
| `license`              | string   | no       | An SPDX license expression                                                  |
| `license-file`         | string   | no       | A file holding a license that has no SPDX identifier                        |
| `authors`              | string[] | no       | The people or organization responsible                                      |
| `wado-version`         | string   | no       | The compiler versions that can build the package (`>=0.5`)                  |
| `publish`              | bool     | no       | `false` keeps the package from being published; `true` when absent          |

`name` and `namespace` are each 1 to 64 characters from `[a-zA-Z0-9_-]`. The
two together, `namespace:name`, are the package's coordinate: its identity in a
registry, and the specifier other packages import it by.

```toml
[package]
namespace = "acme"   # coordinate: acme:geo
name = "geo"
```

Every package has a coordinate, published or not. An application or an internal
tool takes one too, and `publish = false` keeps it out of a registry.

`version` is a full semantic version, so `0.1` is an error. `wado-version` is a
semantic-versioning requirement, such as `>=0.5`.

`license` is checked as an SPDX expression, and one that does not parse is an
error. `license` and `license-file` exclude each other.

```toml
[package]
namespace = "acme"
name = "geo"
version = "0.2.0"
license = "MIT"
license-file = "LICENSE.txt"   # error: `license` and `license-file` are mutually exclusive
```

`lib` names the library world's entry module. That module is what the package
offers other packages ([The Library World](#the-library-world)). A package
declares at least one world ([Selecting a World](./spec-worlds.md#selecting-a-world)).

## Dependencies

A dependency is another package that this one uses. Three tables declare them,
all with the same form:

- `[dependencies]` holds the packages the package's code imports with `use`.
- `[dev-dependencies]` holds the packages only its development needs. They are
  resolved and locked like the others, and the lock file marks them `dev`.
  `wado test`, `wado tool`, `check`, `query`, `dump`, `lean` and the language
  server import them; the commands that build or describe what the package
  ships do not, and there a `use` of one is an error naming it as a
  dev-dependency. Only a build's root package imports its own.
- `[build-dependencies]` holds the Kiln generators its imports run
  ([Kiln Generators](./spec-kiln.md#manifest)).

A key is a coordinate `<ns>:<pkg>` in an open namespace
([Module Source Types](./spec-modules.md#module-source-types)) or an alias
`lib:<nick>`, each half 1 to 64 characters from `[a-zA-Z0-9_-]`. Anything else
is an error.
[Package Specifiers](#package-specifiers) says how a `use` names a key.

```toml
[dependencies]
"acme:geo" = { path = "../geo" }             # a coordinate
"lib:geo" = { path = "../geo" }              # an alias
"lib:geo.v2" = { path = "../geo-next" }      # error: invalid dependency key "lib:geo.v2"
"geo" = { path = "../geo" }                  # error: not a coordinate or an alias
"core:geo" = { path = "../geo" }             # error: `core` is not an open namespace
```

Each value is an inline table that gives the dependency's source: where its code
comes from. A source is a local path, a git repository, or a registry. A field
the entry's source does not take is an error.

Git is the primary source: any repository on any host serves a package, with no
registry to publish to. A path source serves a package beside this one, such as
another member of a workspace. A registry serves a package published under its
coordinate. A git or path dependency offers everything a dependency offers; a
registry dependency offers only what its component exports
([Source Dependencies](#source-dependencies)).

### Path Sources

A `path` source names a directory on the local file system, or a single `.wado`
file.

```toml
[dependencies]
"acme:geo" = { path = "../geo" }             # a directory with its own wado.toml
"lib:shared" = { path = "../shared.wado" }   # one file
"acme:shared" = { path = "../shared.wado" }  # error: a single file has no coordinate
```

A directory must hold a `wado.toml`. A single `.wado` file is a package with no
manifest, so it has no coordinate, and only a `lib:` key names it. A path
dependency is read from disk on every build and is never locked. Packages that
take each other by path, directly or through others, are an error naming the
chain.

A path source may also carry a git or registry source. The build uses the path,
and ignores the other source. Publishing replaces the path with the other
source, so the published package does not point at a directory on the
publisher's machine ([Publishing](#publishing)).

```toml
[dependencies]
# Built from ../shared; published as a dependency on wado-lang:shared ^1.2.0.
"lib:shared" = { path = "../shared", package = "wado-lang:shared", version = "^1.2.0" }
# Built from ../geo; published as a dependency on acme:geo ^1.0.0, its key.
"acme:geo" = { path = "../geo", version = "^1.0.0" }
# Built from ../vendored; published as a dependency on the git repository.
"lib:vendored" = { path = "../vendored", git = "https://github.com/acme/vendored.git", version = "^0.1.0" }
```

A path source that names another member of the same workspace, published in the
same run, needs no other source. The workspace publishes its members in one run
at the version they share ([Workspaces](#workspaces)), so the published package
depends on that member at exactly that version, and no version written in a
manifest can fall behind it. A member that `publish = false` keeps out of the
run is not published, so a path source naming it still needs another source.

> Not yet implemented: a published package records no dependencies. Its
> component carries the code of every library it uses, so neither the
> replacement source nor the member's version is written anywhere.

### Git Sources

A `git` source names a repository by its URL, on any host.

| Field       | Required     | Meaning                                                           |
| ----------- | ------------ | ----------------------------------------------------------------- |
| `git`       | yes          | The repository URL                                                |
| `version`   | one of these | A version requirement, matched against the repository's tags      |
| `ref`       | one of these | A tag, a branch or a commit SHA                                   |
| `directory` | no           | The package's directory inside the repository; the root if absent |

A git source takes exactly one of `version` and `ref`. Giving both, or neither,
is an error.

```toml
[dependencies]
"lib:router" = { git = "https://github.com/user/router.git", version = "^1.0.0" }
"lib:router-next" = { git = "https://github.com/user/router.git", ref = "main" }
"lib:foo" = { git = "https://github.com/org/monorepo.git", version = "^1.0.0", directory = "packages/foo" }
"lib:bad" = { git = "https://github.com/user/bad.git", version = "^1.0.0", ref = "main" }   # error
```

A `version` is matched against the tags that name a version. Leading letters are
dropped from a tag before it is read, so `v1.2.0` and `release1.2.0` both name
`1.2.0`. A tag that is not a version after that is ignored.

`directory` is accepted only beside `git`. A path source names its directory
directly. A `directory` is relative and stays inside the repository: an absolute
path, or one with a `..` segment, is an error. It separates with `/`, so one
directory has one spelling on every OS; a `\` is an error.

Of the repository's git submodules, a git source checks out those inside the
package's directory and inside every package it reaches by `path`, from its
`[dependencies]` or `[build-dependencies]`, and every submodule such a directory
lies inside. The rest are left out: in a monorepo, they belong to other
packages or to no package at all, such as a vendored test suite.

### Registry Sources

A registry source has a `version` and no `path` or `git`. The package comes from
a registry, by its coordinate.

| Field      | Required         | Meaning                                            |
| ---------- | ---------------- | -------------------------------------------------- |
| `version`  | yes              | A version requirement                              |
| `package`  | for a `lib:` key | The coordinate of the package the alias stands for |
| `registry` | no               | A name from `[registries]`; `default` when absent  |

A coordinate key is the package's own coordinate, so it takes no `package`. A
`lib:` key names the coordinate it stands for with `package`. A `lib:` key with
neither `package` nor another source is an error, since nothing says which
package it is.

```toml
[registries]
default = "oci://ghcr.io"
acme = "oci://registry.acme.example/wado"

[dependencies]
"wado-lang:cm-catalog" = { version = "^0.1.0" }                         # default registry
"lib:catalog" = { package = "wado-lang:cm-catalog", version = "^0.1.0" }  # an alias of it
"lib:geo" = { registry = "acme", package = "acme:geo", version = "^0.2.0" }
"lib:nothing" = { version = "^1.0.0" }                                  # error: which package?
```

A registry source with no `registry` field needs `[registries].default`, and
without one it is an error.

### Version Requirements

A `version` in the manifest is a requirement: the range of versions the
dependency may resolve to. It is `latest`, or starts with one of three
operators. A version with no operator is an error.

| Requirement | Meaning                | Accepts                       |
| ----------- | ---------------------- | ----------------------------- |
| `latest`    | the newest release     | every version but pre-release |
| `^1.2.3`    | compatible             | `>=1.2.3, <2.0.0`             |
| `^0.2.3`    | compatible, before 1.0 | `>=0.2.3, <0.3.0`             |
| `^0.0.3`    | compatible, before 0.1 | `>=0.0.3, <0.0.4`             |
| `~1.2.3`    | patch updates only     | `>=1.2.3, <1.3.0`             |
| `=1.2.3`    | exactly this version   | `1.2.3`                       |

`latest` crosses major versions. The lock file holds the version it resolved
to, and `wado update` moves it to the newest release.

```toml
[dependencies]
"acme:geo" = { version = "^0.2.0" }   # OK
"acme:map" = { version = "latest" }   # OK
"acme:ui" = { version = "0.2.0" }     # error: bare version "0.2.0" requires explicit prefix (^, ~, or =)
"acme:io" = { version = "*" }         # error: "*" is not a version requirement; write "latest"
```

A compatibility range is the set of versions `^` accepts from one version: one
major version, one minor before `1.0.0`, one patch before `0.1.0`. Resolution
groups the requirements on a package anywhere in the dependency graph by the
range they fall in. In each group it picks the highest version that meets every
requirement, and when none does, resolution fails and says which requirements
conflict. Two groups resolve to two versions, which are two packages
([One Package, One Set of Types](#one-package-one-set-of-types)). This is how
two `lib:` aliases depend on two major versions of one coordinate.

A release is passed over for the others, the one a lock pins included, when its
source no longer holds it or its own dependencies cannot resolve, such as a
path that leaves its repository or a `ref` its repository no longer holds.
Where no other release meets the requirements, resolution fails and says why
each was passed over. A source that cannot be reached fails resolution: it says
nothing of the release.

The packages one build compiles must agree on the commit of a git package:
two `version` requirements must both hold, and a `ref` names the one commit it
resolves to, which a `version` never selects. Two different `ref`s never agree,
even where they name one commit or the lock pins one. So two packages of one
build that declare one git package by two different `ref`s, or by a `ref` and a
`version`, are an error naming both. Releases of a package that take different
commits are alternatives, and the resolver selects the one that agrees.

> Not yet implemented: the resolver gives each package one version, so
> requirements in two compatibility ranges conflict.

A range is allowed only in `wado.toml`, where a lock file resolves it. A
specifier's `@version` and an inline source's `version` are a bare version
(`1.0.0`), which names exactly that version. An operator or a range there is an
error.

## Package Specifiers

A `use` names a dependency by a coordinate `<ns>:<pkg>` in an open namespace,
or by an alias `lib:<nick>`
([Module Source Types](./spec-modules.md#module-source-types)). Either is
resolved from the `[dependencies]` entry whose key is byte-identical to the
specifier, or from an inline source on the `use`. An undeclared coordinate or
alias is an error.

A key under an open namespace is the dependency's own coordinate. A `path` or
`git` source under such a key must hold the package whose `[package]` declares
that coordinate, and a `use` of a key whose source holds another package is an
error. So must a `path` source whose `package` names the coordinate it is
published as. A build dependency's key and source follow the same rule.

`lib` is the one place an alias lives. An alias renames a dependency, shortens
its name, or tells two major versions apart. A `lib:` key names the coordinate
it stands for with its `package` field ([Registry Sources](#registry-sources)).

```toml
[dependencies]
"docs:regex" = { version = "^0.1.0" }                            # use { … } from "docs:regex"
"lib:rx" = { package = "docs:regex", version = "^0.1.0" }        # use { … } from "lib:rx"
"lib:shared" = { path = "../shared" }                            # use { … } from "lib:shared"
```

### Inline Sources

An inline dependency source lets a single-file script name a dependency with no
`wado.toml`:

<!-- {"source": "wado-cli/tests/fixtures/inline_dependencies.wado"} -->

```wado
use { Regexp } from "docs:regex@1.0.0"
    with {
        registry: "oci://ghcr.io/acme",
        integrity: "sha256:9ceb5c04e3b1d3f0a2a8f4f7e0e6a1c5b2d4f6a8c0e2b4d6f8a0c2e4b6d8f0a2",
    };
use { Router } from "lib:router" with { git: "https://github.com/user/router.git", ref: "v1.0" };
use { greet } from "lib:greet" with { path: "../greet" };
use { Parse } from "lib:rx"
    with {
        registry: "oci://ghcr.io/acme",
        package: "docs:regex",
        version: "1.0.0",
        integrity: "sha256:9ceb5c04e3b1d3f0a2a8f4f7e0e6a1c5b2d4f6a8c0e2b4d6f8a0c2e4b6d8f0a2",
    };
```

The specifier is a dependency key, as a `[dependencies]` key is. An inline
source takes the same fields as a `[dependencies]` value: `git`, `ref`,
`directory`, `registry`, `package`, `path`, and an exact `version`. An inline
source and a `wado.toml` entry for the same specifier are mutually exclusive.
Any module may write one, a module in no package included.

A `path` is relative to the directory of the module that writes it, so two
modules name one package by different paths. A `path` source takes no other
source key and no version: it is taken as it is. A remote module cannot write
one.

A registry source is pinned to the digest of its component, as a
[remote file](./spec-modules.md#remote-modules) is. The pin comes from one of
two places:

1. The `use` writes it as `integrity: "sha256:<64 lowercase hex digits>"`.
2. The `wado.lock` of the package that builds the program records it as a
   `[[package]]` entry, or a `[[build-dependency]]` entry for a module of a
   git generator ([Kiln](./spec-kiln.md#manifest)). Where the lock
   has none at the version the source names, the build takes the digest the
   tag names and adds the entry.

A build in no package has no `wado.lock`, so its `use` must write the pin. The
error for a missing pin names the digest to write. `wado update` takes each
entry afresh, as it takes remote pins.

## Registries

`[registries]` gives registry URLs short names. A registry source picks one with
its `registry` field, and `default` is the one a source without the field uses.

```toml
[registries]
default = "oci://ghcr.io"
acme = "oci://registry.acme.example/wado"
```

A registry is an OCI registry, written `oci://<host>[/<prefix>]`. The package
`namespace:name` at version `x.y.z` is the image `<host>/<prefix>/<namespace>/<name>`
tagged `x.y.z`. With the `default` above, `wado-lang:cm-catalog` version `0.1.0`
is `ghcr.io/wado-lang/cm-catalog:0.1.0`. That image holds the library world. Each
other world a package publishes is its own image, one path segment further down,
named after the world with `:` and `/` written as `-`:
`ghcr.io/wado-lang/gale/core-kiln-generator:0.0.9`.

A registry package is a prebuilt component. Its specifier imports the
interfaces the component exports, as a `use` of a component file does
([Components](./spec-modules.md#components)). The package's `export` items sit
in its default interface, so they import by bare name, as from a source
dependency. A `pub` item the component does not export does not reach the
consumer. Whether a registry package will also carry its `pub` items to a Wado
consumer is undecided
([WEP: Provider Metadata](./wep-2026-07-26-provider-metadata.md)):

<!-- {"source": "example/hello-packages/src/main.wado"} -->

```wado
use { println, Stdout } from "core:cli";
use { id_list_u8, id_string, id_u32 } from "wado-lang:cm-catalog";
```

<!-- {"source": "example/hello-packages/src/main.wado"} -->

```wado
let n = id_u32(42);
let s = id_string("hello");
```

## The Library World

A package offers other packages its library world
([What is a World?](./spec-worlds.md#what-is-a-world)). The world's entry module
is the file `[package].lib` names, and a specifier that names the package
imports that module. A dependency without `[package].lib` cannot be imported,
unless it is a single `.wado` file named by a path source, which is its own
entry module. Such a file is a package with no manifest, whatever package's
tree holds it, so it declares no dependencies of its own.

These two files are a package `geo`, with `lib = "src/lib.wado"`:

<!-- {"fixture": "sub/spec_packages_geo/lib.wado"} -->

```wado
// geo/src/lib.wado - the file `[package].lib` names
pub use { Square } from "./shapes.wado";

pub fn area(s: Square) -> i32 { return s.side * s.side; }

pub fn map_sides<T>(squares: List<Square>, f: fn(i32) -> T) -> List<T> {
    return squares.into_iter().map(|s| f(s.side)).collect();
}

export fn unit_side() -> i32 { return 1; }

internal fn scale() -> i32 { return 2; }

fn margin() -> i32 { return 0; }

pub fn grown(s: Square) -> Square { return Square { side: s.side * scale() + margin() }; }
```

<!-- {"fixture": "sub/spec_packages_geo/shapes.wado"} -->

```wado
// geo/src/shapes.wado - a file the entry module re-exports from
pub struct Square { pub side: i32 }

pub fn perimeter(s: Square) -> i32 { return s.side * 4; }
```

### What a Dependency Offers

A package that depends on `geo` may import the entry module's `pub` and `export`
items, and the names it re-exports with `pub use`
([Visibility](./spec-modules.md#visibility)):

<!-- {"fixture": "spec_packages_library_api.wado"} -->

```wado
// app/src/main.wado - `"lib:geo" = { path = "../geo" }` in app/wado.toml
use { Square, area, grown, map_sides, unit_side } from "lib:geo";

test {
    let s = Square { side: 3 };
    assert area(s) == 9 && grown(s).side == 6;
    assert map_sides([s, Square { side: unit_side() }], |n| n * 10) == [30, 10];
}
```

An `internal` item stays inside `geo`, and a private one inside its file. Naming
either from another package is a compile error:

<!-- {"fixture": "spec_packages_internal_err.wado"} -->

```wado
use { scale } from "lib:geo";   // error: `internal` to the geo package
```

<!-- {"fixture": "spec_packages_private_err.wado"} -->

```wado
use { margin } from "lib:geo";   // error: private to geo's entry module
```

The specifier reaches the entry module and nothing else. A `pub` item of another
file in the package reaches a consumer only when the entry module re-exports it.
`perimeter` is `pub` in `shapes.wado`, but `lib.wado` does not re-export it:

<!-- {"fixture": "spec_packages_other_file_err.wado"} -->

```wado
use { Square, perimeter } from "lib:geo";   // error: `perimeter` is `pub` in a file the entry does not re-export
```

### Exported Files

`[package].exports` lists further files a consumer may import, each by its path
from the package root:

```toml
[package]
namespace = "acme"
name = "geo"
version = "0.1.0"
lib = "src/lib.wado"
exports = ["src/shapes.wado", "assets/geo.g4"]
```

A consumer names an exported file as `"<specifier>/<path>"`, such as
`"lib:geo/src/shapes.wado"`, and may import every `pub` item in it. A file that
`lib` and `exports` both reach is one module, so its types are the same types
either way. `#include_str` and `#include_bytes` name an exported file the same
way ([Literals](./spec-literals.md#include_str-and-include_bytes)).

- An entry is a relative path with an extension. It has no empty, `.` or `..`
  segment, no `\` and no leading `/`, and no entry is listed twice.
- The path in a specifier is compared to the entries after NFC normalization,
  with case compared exactly. A path no entry names is an error naming the
  package, whether or not the file exists.
- `wado publish` refuses a list naming a file the package does not carry.

### Source Dependencies

A `path` or `git` dependency is Wado source. It is compiled into the consuming
program, and its `pub` items cross as Wado declarations. A `pub` signature may
therefore take a closure, a generic or a trait, which no component interface can
carry. `map_sides` above is one. So is the `run_cli` that
`package-gale-highlight-wado` imports from its `wado-lang:gale` path dependency:

<!-- {"source": "package-gale-highlight-wado/src/main.wado"} -->

```wado
use { highlight } from "./lib.wado";
use { run_cli } from "wado-lang:gale";
```

<!-- {"source": "package-gale-highlight-wado/src/main.wado"} -->

```wado
export fn run() with (Stderr, Environment, Preopens, MonotonicClock) {
    run_cli(|src: &String| highlight(*src), args());
}
```

A registry dependency is a component, so a consumer reaches only what the
component exports ([Registries](#registries)), and no exported file.

Whatever its source, a dependency's types and traits are foreign to the
consumer when the orphan rule asks
([Package Boundary](./spec-traits.md#package-boundary)).

### One Package, One Set of Types

A package is compiled once into a program, however many keys name it. Two keys
whose sources are the same package reach the same declarations, so a type
imported through one is the type imported through the other:

<!-- {"fixture": "spec_packages_one_package.wado"} -->

```wado
// Two [dependencies] keys whose sources are the same package
use { area } from "lib:geo";
use { Square } from "acme:geo";

test {
    assert area(Square { side: 2 }) == 4;   // one package, so one `Square`
}
```

A package is one coordinate in one compatibility range
([Version Requirements](#version-requirements)), so two directories that
declare it are one package claimed twice. The first one the build reaches holds
the package, the entry's own package first, and a `use` that reaches the second
one is an error, wherever in the dependency graph it sits. Resolving the path
dependencies of one package that reach both is an error naming the two
directories. A path is text: it is joined onto the directory of what declares it,
and `.` and `name/..` are folded out by text. Two spellings that fold to one
text are one place. A symbolic link is not resolved, so one directory reached
under two names is two places. Versions in two compatibility ranges are two
packages.

A `use` resolves against the manifest of the package its module belongs to. A
`use` inside a dependency resolves against that dependency's own
`[dependencies]`, never the consumer's. A consumer cannot import a dependency's
dependency without declaring it in its own manifest. The same holds for a file
reached by a path: it belongs to the package whose tree holds it, declared as a
dependency or not, and a file in no package declares nothing. A dependency's
entry module reached by a path, a single-file dependency's included, is that
dependency's module: one file is one module however a `use` reaches it.

### The Library World as a Component

Built on its own, the library world is a component. It exports one interface,
the package's default interface, which carries every `export` item of the entry
module and no `pub`-only item. Its functions never become world-level exports,
whatever their signatures name. The interface is named after the package,
`<namespace>:<name>/<name>@<version>`. The world itself is named `root`, so no
package may take that name, in any letter case. An entry module that exports nothing gives the
component no interface, and building it is an error.

## The Lock File

`wado.lock`, beside `wado.toml`, records the exact version each registry and
git dependency resolved to. A build uses the versions the lock file records.
Committing it makes every build of the package use the same dependencies. This
is the lock file of `example/hello-packages`:

```toml
# This file is auto-generated by wado. Do not edit manually.

[[package]]
id = "registry+oci://ghcr.io/wado-lang:cm-catalog"
version = "0.0.46"
integrity = "sha256:3dd18a7f532b8fef96256325b8ba51c4d480fadf4142c68fc0ffe440a3d8a24b"
deps = []

[[build-dependency]]
id = "registry+oci://ghcr.io/wado-lang:gale"
version = "0.0.46"
integrity = "sha256:5490a83294a0f16a0103c627dadeca066f0b26051ad168e20cf1a40dd420bd81"
component = "core:kiln/generator"
deps = []
```

The lock file has no header and no format version. A build that reads one an
older `wado` wrote migrates it, keeping every pin, writes it back, and warns
that it refreshed the lock.

Each `[[package]]` entry is one resolved package, direct or transitive. Each
`[[build-dependency]]` entry is one resolved generator, or a package a git
generator depends on, in the same form:

| Field          | Present for                                 | Meaning                                                                     |
| -------------- | ------------------------------------------- | --------------------------------------------------------------------------- |
| `id`           | every entry                                 | The package's source and identity                                           |
| `version`      | every entry                                 | The exact version                                                           |
| `url`          | a git package                               | The repository URL, as a manifest writes it                                 |
| `resolved-ref` | a git package                               | The commit SHA the version resolved to                                      |
| `ref`          | a git package a `ref` selects               | The `ref` the manifest declared, which `resolved-ref` is the commit of      |
| `directory`    | a git package                               | The source's `directory`; absent for the repository's root                  |
| `integrity`    | a registry package                          | The digest of the downloaded package, as `sha256:<hex>`                     |
| `component`    | a component a package publishes for a world | The world, when the entry pins that component rather than the package's own |
| `dev`          | a development package                       | `true` when only `[dev-dependencies]` reach the package                     |
| `undeclared`   | a package no manifest reaches               | `true` when only what is out of the lock's reach reaches the package        |
| `world`        | when it has any                             | The package's `[world]` table, as an inline table                           |
| `deps`         | every entry                                 | The entries the package depends on, each as `<id>@<version>`                |

An `id` is `registry+<registry URL>/<coordinate>` for a registry package. The
same coordinate in two registries is two packages. An entry whose `id` begins
with neither `registry+` nor `git+`, or that lacks a field its source is listed
for above, makes the lock [unreadable](#an-unreadable-lock).

A git package's `id` is `git+<repository>#<directory>`, or `git+<repository>`
for the package at the repository's root. `<repository>` names the repository
however its URL is spelled: the host, lowercased, then the path, with no
scheme, no `user@`, no trailing `/` and no trailing `.git`. The path keeps its
letter case. A local repository is `file` followed by its absolute path,
`.git` included, as `r` and `r.git` are two directories. So
`https://GitHub.com/acme/mono.git` and `git@github.com:acme/mono` are one
repository, `github.com/acme/mono`, and two dependencies naming one package
there resolve to one entry. The package is fetched from the URL a manifest
writes, which the entry records as `url`.

A registry package publishes a component for each world it declares
([Registries](#registries)), each with its own digest. So an entry with a
`component` pins another artifact than the entry of the same `id` without one,
and the two are two pins: a build that runs a package's generator and links
its library takes one of each.

Entries are sorted by `id`, then by `component`, an entry without one first,
then by `version`.

A path dependency has no entry.

### Remote Pins

Each `[[remote]]` entry pins a [remote file](./spec-modules.md#remote-modules)
that no `use` pins itself. A build writes the entry the first time it reads the
file, recording the digest it read. Every later read is held to that digest.

```toml
[[remote]]
url = "https://huggingface.co/onnx-community/model/resolve/0123abc/model.onnx"
extent = 4096
integrity = "sha256:10159baf262b43a92d95db59dae1f72c645127301661e0a3ce4e38b295a97c58"
```

| Field       | Present for            | Meaning                                                        |
| ----------- | ---------------------- | -------------------------------------------------------------- |
| `url`       | every entry            | The file's URL, as the source writes it                        |
| `extent`    | a part of a Kiln input | How many leading bytes the digest covers                       |
| `integrity` | every entry            | The digest of those bytes; with no `extent`, of the whole file |

One URL may have several entries, one per extent read. A read of a new extent
is held to the entries the URL already has, since a probe's extent is decided by
the bytes inside it: content that moved it has changed. Entries are sorted by
`url`, then by `extent`. `wado update` online drops them and walks every entry
of every member as a build would before it compiles, each declared world's and
each file `wado test` runs, so it records what those builds would read, and
fails where it cannot read one. It compiles no entry, so an error in an entry
is the next build's to report; a generator it runs compiles as in a build. That
is how a package accepts new content at a URL. Offline it keeps them, as
[Locked and Offline Runs](#locked-and-offline-runs) says.

### What a Build Pins

A build reads one lock, its root package's, and the lock pins every package the
build reaches. A dependency's own lock is never read.

Where the lock does not pin a package's git or registry dependency, the build
resolves every package the lock pins for, as `wado update` would, and with them
that package, its dev-dependencies aside. So the version it locks meets every
member of a workspace, not only the member the build starts from. A package the
build already took keeps its version, and every other pin stays. The build adds
each new pin to the lock and warns that it refreshed the lock. What the cache
holds never selects a version.

One build takes one version of each package, a lock pin it used included. So do
the builds of one command between them, such as the entries `wado update` walks
and `wado test` builds, since they write one lock. The build fails, naming both,
where:

- a later resolution selects another version or commit of a package it took;
- another build replaced or added a pin since this one read the lock, with a
  version, commit or digest this one did not take: writing over that pin would
  leave the lock naming what the other build did not build;
- the tag of a registry version the lock pins now names another digest than the
  lock records: the tag was republished, and only `wado update` takes what it
  names now.

A build in no package has no lock to add pins to, and warns that it resolved
them afresh.

### Stale Pins

A pin a manifest's `version` requirement has moved past pins nothing: the build
resolves that package afresh, replaces the pin, and warns. A `ref` keeps the
commit the lock pins until `wado update`, while the manifest declares the `ref`
the lock records. A different `ref`, a commit spelled out included, pins
nothing in the same way. An inline git source's `ref` keeps the commit the lock
pins as a manifest's does.

A resolution of every package the lock pins for, which a build runs as above
and `wado fetch` runs always, drops each other pin it does not reach, and warns.
It keeps a pin marked `undeclared` ([Undeclared Pins](#undeclared-pins)) and a
pin another build added since this one read the lock.

### Undeclared Pins

Some packages are out of the lock's reach: a package a `use` reaches by a
relative path that no manifest declares, or one an inline source names. A pin
taken for such a package, or for a generator only such a package declares, is
marked `undeclared`, unless a manifest of the lock's scope reaches that package
too. A resolution keeps it, since another build may reach that package where
this one does not. `wado update` online drops the pins marked `undeclared`, as
it drops remote pins, and records those its builds of the members take again;
offline it keeps them. A build of a package outside the members records its own
again.

### Concurrent Runs

A build or a `wado fetch` that would read the lock while `wado update` of
another process runs on it fails, and so does a `wado update` while one reads
it. Each needs to write the package's `build/`, and fails where it cannot.

### `wado query` and the Lock

`wado query` keeps the lock as a build does, everything in this section
included. Where that fails, it reports the reason against the dependency rather
than failing, and a lock it cannot write it warns about. Under `--locked`, a
lock it would change fails it, as it fails a build.

### An Unreadable Lock

A build that finds a lock whose content is not a lock, such as one a merge
conflict left, writes it afresh, as `wado update` would, and warns that it
refreshed the lock. Its remote pins are lost with it, so the build records each
remote file it reads again. Where the dependencies cannot be resolved, the
build removes the lock instead, since it pinned nothing the build could read. A
lock the build cannot open is an error.

### A Member's Lock

A workspace has one lock, beside its `wado-workspace.toml`, which pins every
member as one graph. A member holding a `wado.lock` of its own would pin it
apart from the others, so a build of any member, `wado update` and `wado fetch`
merge that lock into the workspace's and remove it, warning that they did. The
workspace's pin wins where both pin a package. A workspace lock that is not a
lock is first written afresh, as [An Unreadable Lock](#an-unreadable-lock)
says, and a member's lock is merged into that; until then it is left in place.
A member's lock whose content is not a lock pins nothing to merge, and is
removed all the same.

### Locked and Offline Runs

Every command that reads the dependency graph takes three flags: `wado update`,
`wado fetch`, `wado publish`, and each command that compiles or analyzes a
program.

- `--locked` fails where the run would change the lock: a pin to add or move, a
  lock to migrate, merge or write afresh, or, under `wado update`, a resolution
  that differs from the lock. The lock is left as it was.
- `--offline` fails where the run would reach the network: a registry, a git
  remote, or a remote file. What the lock pins and the cache holds is read as
  usual. A resolution takes each package the lock pins at its pin, listing no
  other version, and an abbreviated commit is the one the clone holds. So
  `wado update` keeps each pin a manifest still declares, each pin marked
  `undeclared`, and each remote pin, which only the network could take afresh.
- `--frozen` is `--locked` and `--offline` together.

A run that needs neither succeeds under both, so `--frozen` in CI says that
the committed lock and a warm cache build the package. `wado publish` uploads,
so it takes `--offline` only with `--dry-run`.

## Workspaces

A workspace is a set of packages developed together. It is not a package itself:
it is declared by a `wado-workspace.toml`, which has no `[package]`, and no
`wado.toml` shares its directory. Its `[workspace]` table's `members` lists the
member directories, each a path relative to the workspace's directory. A
package under the workspace that `members` leaves out is in no workspace:

```toml
[workspace]
members = ["packages/cli", "packages/core"]

[workspace.package]
version = "1.2.0"
repository = "https://github.com/example/tools"
namespace = "example"
license = "MIT"
authors = ["Alice <alice@example.com>"]
```

A member is named, never matched. An entry is `/`-separated on every host, and
one that is empty, absolute, or holds a `..`, a `*`, a `\` or a `:` is an
error. So the members are what the file says, whatever other directories sit
beside them. A named directory without a `wado.toml` is not a member yet.

`[workspace.package]` holds metadata every member inherits, with no marker in
the member. A member inherits the fields in one of two ways:

| Field          | Inheritance                                                               |
| -------------- | ------------------------------------------------------------------------- |
| `version`      | Forced: a member that sets the field is an error                          |
| `repository`   | Forced                                                                    |
| `namespace`    | Forced                                                                    |
| `license`      | A default the member may replace                                          |
| `license-file` | A default the member may replace; resolved from the workspace's directory |
| `authors`      | A default the member may replace                                          |
| `wado-version` | A default the member may replace                                          |

Forcing the identity fields keeps every member on one version, from one
repository, under one namespace. `license` and `license-file` are one setting: a
member that sets either replaces both.

```toml
# package-grog/wado.toml, a member of the workspace above
[package]
name = "grog"
version = "0.1.0"   # error: [package].version is inherited from [workspace.package]; remove it from this member
lib = "src/lib.wado"
```

Any other `[package]` field belongs to the member. A key in `[workspace.package]`
that is not one of the seven draws the unknown-key warning.

`[workspace.dependencies]` and `[workspace.dev-dependencies]` declare a
dependency once for every member. Their keys and values are those of
`[dependencies]`. A member takes one with `{ workspace = true }` under the same
key, in the matching table, and takes no other field there.

```toml
# wado-workspace.toml
[workspace.dependencies]
"acme:geo" = { git = "https://github.com/acme/geo.git", version = "^0.2.0" }

# packages/app/wado.toml
[dependencies]
"acme:geo" = { workspace = true }
```

> Not yet implemented: a `{ workspace = true }` entry is an error.

Besides `[workspace]`, the file holds only `[registries]`, which publishing the
workspace resolves every member against.

## Path Patterns

A path pattern names a set of paths. `[test]` and `[format]` in the manifest,
and the `wado` options `--exclude` and `--filter` all take one. Whoever takes a
pattern says what it is relative to. What git ignores is git's to answer, so a
`.gitignore` is not a path pattern.

A pattern is a sequence of components separated by `/`:

| Component        | Matches                                                        |
| ---------------- | -------------------------------------------------------------- |
| `**`             | Zero or more whole components                                  |
| Text with no `*` | One component spelled exactly so                               |
| Text with `*`    | One component; each `*` matches any run of characters, or none |

A pattern matches a path when its components match the path's components in
order, each consumed whole. So `*` never matches a `/`, and `dir/**` matches
`dir` itself as well as everything below it. `**/x.wado` matches `x.wado` at
any depth.

Every other character stands for itself: `?`, `[` and `\` included. A match is
case-sensitive, and a name starting with `.` is not special.

A pattern is malformed, and an error where it is read, when it:

- is empty, or only `.` components,
- has an empty component (`a//b`, a leading or a trailing `/`),
- has `**` inside a longer component (`a**`), or
- has a `..` component, which no path it is matched against holds.

A `.` component is skipped, in a pattern and in a path alike, so
`./packages/*` is `packages/*`. The root of an absolute path is an empty first
component, which only a leading `**` matches.

## Publishing

Publishing puts a package in a registry, under its coordinate. A package is
publishable when all of these hold:

- `[package].publish` is not `false`.
- `[package]` has a `description`, a `repository` and at least one entry in
  `authors`.
- `[package]` has a `license` or a `license-file`.
- Every `[dependencies]` and `[build-dependencies]` entry has a source that
  another machine can reach. A path source needs a git or registry source beside
  it, which replaces it in the published package, unless it names a workspace
  member the same run publishes.

Each world a package declares is published as its own component
([Registries](#registries)). A `[world]` entry in table form keeps one world
back:

```toml
[world]
"wasi:cli/command" = "src/main.wado"                                 # published
"core:kiln/generator" = "src/generator.wado"                         # published
"wasi:http/service" = { entry = "src/server.wado", publish = false } # not published
```

`[package].publish = false` keeps the whole package back, whatever its worlds
say. A package with no publishable world has nothing to publish, which is an
error.

### Package Metadata

`wado build` and `wado publish` embed the `[package]` metadata in the component,
in the `wasm-metadata` custom-section format. `wado compile`, which reads no
manifest, embeds none. `--no-embed-metadata` leaves it out, and so does `-Os`,
unless `--embed-metadata` asks for it. A registry reads each field as an OCI
annotation:

| `[package]` field | OCI annotation                           |
| ----------------- | ---------------------------------------- |
| `description`     | `org.opencontainers.image.description`   |
| `homepage`        | `org.opencontainers.image.url`           |
| `repository`      | `org.opencontainers.image.source`        |
| `documentation`   | `org.opencontainers.image.documentation` |
| `license`         | `org.opencontainers.image.licenses`      |
| `license-file`    | `org.opencontainers.image.licenses`      |
| `authors`         | `org.opencontainers.image.authors`       |
| `version`         | `org.opencontainers.image.version`       |
| (the git commit)  | `org.opencontainers.image.revision`      |

`repository-directory` has no OCI annotation. It is embedded in the custom
section `org.wado-lang.package.repository-directory` alone. `authors` is
written comma-separated. A `license-file` is written as
`LicenseRef-<name>`, and the file's text is embedded in the custom section
`org.wado-lang.license`. The revision is the commit the package's tree is at,
and a tree with uncommitted changes to tracked files gets none, which
`wado publish` warns about. An untracked file does not count.

## Tools

The `wado` command reads the manifest and the lock file.

### Resolving, Fetching and Publishing

`wado update` resolves the dependencies afresh and writes `wado.lock`. It then builds each
entry of each member, every world and every file `wado test` runs, and records
what those builds reach as any build does. A build of a member after it changes
nothing in the lock. An update that fails leaves the lock as it was.

`wado fetch` downloads what the lock file records, the pins marked `undeclared`
included, resolving what it does not pin as a build does, and records that in
the lock as a build does. A dependency or generator it cannot download fails it.

`wado publish` checks the rules in [Publishing](#publishing) and uploads each
publishable world.

### Running a Tool

`wado tool <key>` runs a dependency's `[world]."wasi:cli/command"` entry,
whichever of `[dependencies]` and `[dev-dependencies]` declares it. The
dependency needs no `lib`. The entry is built under the dependency's own
manifest, with the dependency and what it reaches resolved as the consumer's
build resolves them: a path source read from disk, and the rest at what the
consumer's lock pins. A single-file dependency runs that file.

`wado tool <file>` runs a file of the package as `wado run` does, with the
imports [Dependencies](#dependencies) gives `wado tool`. An argument naming an
existing file is a file, and anything else is a key.

> Not yet implemented: `wado tool` runs a registry dependency.

### Building a Package

`wado build` builds every world the package declares, each to
`build/<world>.wasm` under the package root. `<world>` is the world's fully
qualified name without its `@version`, with `:` and `/` written as `-`:
`build/wasi-cli-command.wasm`. The library world builds to `build/lib.wasm`.
A file argument builds that file alone, as
`wado compile` does, and `-o` names the output.

`wado check` with no file checks what `wado build` would build. Given a file, it
checks that file alone, for the world whose `[world]` entry names it, or else
for the library world, which asks for no entry point. `--world` selects another
world either way.

### The Dependency Cache

Git and registry dependencies are kept under the Wado root, a directory a
person may browse. It is `WADO_ROOT` where that is set, else the `root` of
`$XDG_CONFIG_HOME/wado/config.toml`, else `~/wado/`. A config file another user
could have written is ignored whole, with a warning.

| Source   | Directory under the root                                      |
| -------- | ------------------------------------------------------------- |
| Registry | `<host>/<namespace>/<name>/<version>/<algorithm>-<hex>/`      |
| Git      | `<host>/<owner>/<repo>/`, a clone of the repository           |
| Git      | `<host>/<owner>/<repo>/.worktrees/<version>-<commit prefix>/` |

A git repository is cloned once, at the layout `ghq` uses, so a root shared
with `ghq` shares the clones. Each commit a lock pins is a worktree of that
clone, named by its version and the first 8 hex digits of the commit.

`wado clean` removes the worktrees, which `wado fetch` makes again from the
lock. `--all` removes the whole Wado root, and with it anything else kept there,
such as the clones of a root shared with `ghq`. `--global`
instead removes the user cache, `$XDG_CACHE_HOME/wado` (else `~/.cache/wado`),
where `run`, `serve`, `test` and `core:eval` keep what they built for files in
no package. A package keeps its own in its `build/`. Neither form needs a
package.

### Creating Packages

These commands create what this chapter describes:

| Command                    | Creates                                                          |
| -------------------------- | ---------------------------------------------------------------- |
| `wado init`                | a package in the current directory                               |
| `wado new <dir>`           | `<dir>` and a package in it: `mkdir -p <dir>`, then `init` in it |
| `wado workspace init`      | a workspace in the current directory, with no members            |
| `wado workspace new <dir>` | `<dir>` and a workspace in it                                    |

A new package is laid out as
[the standard package layout](./spec-package-standard.md) says. It declares the
library world unless `--cli` asks for the command world alone. Its name is its
directory's unless `--name` gives one. A file of the layout that is already
there is kept, except that an existing `wado.toml` is refused unless `--force`
replaces it. A `new` that fails removes the directories it created.

A package created under a workspace is a member of it. Where `members` does not
already name the package's directory, `init` adds the directory to `members`.
The exception is a directory git ignores, such as scratch space: a package
there stays out of the workspace. A workspace that itself sits in ignored space
takes every new package, since git reads no ignore rule inside it, and a
directory `members` already names stays a member, ignored or not.
`wado workspace add <dir>` adds a package that is already there, ignored or not.

Rationale: [WEP: Package Manifest](./wep-2026-02-14-package-manifest.md) and
[WEP: Package and Module Specifier Syntax](./wep-2026-06-17-package-module-syntax.md).
