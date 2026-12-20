# WEP: Package Manifest (`wado.toml`)

## Context

Wado began with single files (`wado run file.wado`) and relative imports. A
growing ecosystem needs more:

- an identity to publish a package under;
- dependencies from git, a registry or a local path, with their own
  dependencies resolved;
- development-only dependencies kept out of what ships;
- reproducible builds.

A single `.wado` file with no manifest must keep working.

[Packages](./spec-packages.md) states the rules. This WEP records why they are
what they are.

## Decision

### One manifest, and a file without one

A package is described by `wado.toml` at its root. A file with no `wado.toml`
above it still compiles. It names a dependency by giving its source inline on
the `use`, with an exact version, since it has no lock to resolve a range.

Every package has a coordinate, `namespace:name`, published or not
([WEP: Every Package Has a Coordinate](./wep-2026-11-24-required-namespace.md)).
`publish = false` keeps a package out of a registry.

A field name the schema does not define warns rather than fails: a typo is
reported and the build goes on. A dependency key is a name the package chooses,
not a field, so a malformed one is an error.

### `[package]` is the only source of metadata

The human-facing fields live in `[package]`, not in a registry-specific table,
and there is no `wkg.toml`. Each field maps to a standard
`org.opencontainers.image.*` annotation when published. A field with no OCI
key uses `org.wado-lang.package.*`. `license` is an SPDX expression, and a
license with no SPDX identifier uses `license-file` instead. `repository` stays
a bare repository URL, so a registry can link to it. A package inside a
monorepo records its directory in `repository-directory`.

`created`, `keywords` and `categories` are left out: the registry tool owns
publish timestamps, and the other two have no OCI key to reach a registry by.

### Worlds by their Component Model names

`[world]` is keyed by the world's fully qualified name (`"wasi:cli/command"`).
A new world needs no new manifest field, and the key says which world the
entry conforms to. The library world has no fixed name, so `[package].lib`
declares it.

The section is `[package]`, not `[project]`, after the Component Model's
package (`package ns:name@version` in WIT).

### A dependency key is its specifier

A `[dependencies]` key is byte-identical to the `from "…"` specifier that names
it: an open coordinate `ns:pkg`, or a `lib:` alias
([WEP: Package and Module Specifier Syntax](./wep-2026-06-17-package-module-syntax.md)).
No other key is accepted. A real identity and a local alias are told apart on
sight, and `lib` is the one place an alias lives.

### Sources: git first

Git is the primary source: any repository on any host serves a package, with no
registry to publish to. `directory` is a field of its own, because git has no
subdirectory URL syntax and the conventions that add one (`//subdir`,
`#subdirectory=`, `?path=`) do not agree.

A git source takes `version` or `ref`, never both and never neither, so the
intent is always written out. A `version` is matched against tags, with a
leading run of letters dropped (`v1.0.0`).

A path source serves a package beside this one. It may also carry a git or
registry source, which replaces it when the package is published. One entry
then serves both local development and the published package, with no separate
`[patch]` table as Cargo needs.

There is no `url` source. A remote module (`use … from "https://…"`) stays a
source-level feature until something appears that git or a registry cannot
serve.

### Registries are OCI

A registry is an OCI registry, and the content digest is the integrity check.
The warg protocol is dropped: its registry is archived, and `wasm-pkg-tools`
defaults to OCI.

`wado publish` hands the upload to `wkg`, whose credentials come from the OCI
credential store or `WKG_OCI_USERNAME` / `WKG_OCI_PASSWORD`. Wado stores none.
Pulling does not go through `wkg`: resolving a dependency is a hot path that
must not need another binary. A pull uses only the credential stored for the
registry's host. A package names the host its dependencies come from, so a
credential bound to no host would reach whatever registry a package someone
else wrote names.

Each world a package publishes is its own artifact. A component's world is its
whole signature, and one OCI tag holds one component. The world is a path
segment of the repository, `…/<ns>/<name>/<world>`, so the coordinate never
carries it and the version stays the only tag.

### Wado-to-Wado Optimization

A Wado package consumed by Wado skips the Canonical ABI: its modules compile
into the consumer's component, and the two share Wasm GC types directly. A call
across packages then costs what a call inside one does. It is also the only
path a `pub`-only item can take, since a generic, a closure or a trait has no
Component Model form. A registry package that carries its Wado source is to be
consumed the same way
([WEP: Provider Metadata](./wep-2026-07-26-provider-metadata.md)).

| Consumer → Producer                      | Path                                   |
| ---------------------------------------- | -------------------------------------- |
| Wado → Wado source                       | Canonical ABI skipped; GC types shared |
| Wado → `.wasm` with Wado source attached | Canonical ABI skipped; GC types shared |
| Wado → any other `.wasm`                 | Canonical ABI                          |
| any → Wado `.wasm`                       | Canonical ABI                          |

The path is invisible to a program. An `export` item behaves as the Component
Model boundary says it does on either path, and only its cost differs.

### Versions

A `version` requirement needs an operator (`^`, `~`, `=`) or `latest`. A bare
`1.2.3` is an error, so nobody has to ask whether it means exactly that version
or `^1.2.3`.

Resolution uses PubGrub. It picks the highest compatible version, so users get
fixes without every library raising its minimums, as Go's minimum version
selection needs. It also explains a conflict. The cost is a lock file for
reproducibility, which Wado wants anyway.

Requirements group by compatibility range, and each group resolves to one
version. Two ranges are two packages, as the Component Model keeps the types of
two instances apart. Cycles are an error, because a component graph is
instantiated in order.

### Dev-dependencies are imported by command

`[dev-dependencies]` are imported by the command, as Cargo's are, never by
where a module sits: no directory has a meaning to the toolchain. Judging the
body by which modules a test reaches would make one module's diagnostics depend
on another's imports. So a body module importing a dev-dependency passes
`wado test` and fails `wado build`.

A dependency that declares a command world is a tool, which `wado tool` runs at
the version the consumer's lock pins. The tool's own dependencies are pinned by
that lock too, so running it writes nothing into the dependency's checkout.

### The lock

One lock pins a build, its root package's or its workspace's. A dependency's
own lock is never read. A build finds a stale pin by solving the manifest
against the lock, not by hashing `wado.toml`. A hash says only that something
changed, while the solve says which pins no longer hold, so an edit that
touches no requirement re-resolves nothing.

The lock is meant to be self-sufficient: what a build needs to find each
package's modules, read from the lock alone.

An `integrity` carries its algorithm (`sha256:<hex>`), so another algorithm can
come in without changing the lock's schema. It is meant as the digest of the
bytes downloaded.

### Workspaces

A workspace is declared by `wado-workspace.toml`, which is not a package. So a
`wado.toml` is always a package, and its directory is a package root without
exception. Cargo lets one root `Cargo.toml` be both. An early Wado did too,
and a `[workspace]`-only `wado.toml` became a package root that held no package.

Members inherit `[workspace.package]` with no marker. `version`, `repository`
and `namespace` are forced, and `wado publish` runs only from the workspace's
root and publishes every member at once. One definition site, and one release,
keep members from drifting to mismatched versions. Cargo makes inheritance
opt-in per field, and a crate that leaves it out keeps its own version.
Leaving the workspace is the only way to diverge.

`[workspace.dependencies]` and `[workspace.dev-dependencies]` declare a
dependency once for every member. A member takes one explicitly, with
`{ workspace = true }`: unlike metadata, a dependency is not inherited by every
member.

## Known gaps

- Semver-incompatible versions of one package cannot coexist. The resolver
  gives each package one version, so two requirements from different
  compatibility ranges conflict instead of resolving to two packages. The same
  holds for two `lib:` aliases whose `package` names one coordinate at two
  major versions.
- `workspace = true` and `[workspace.dependencies]` /
  `[workspace.dev-dependencies]` are parsed but not resolved. The resolver
  reports "workspace resolution is not yet supported", and the compiler host
  skips such an entry, so a `use` of it is an unknown module.
- `wado tool` refuses a registry dependency. Publishing pushes each world as an
  artifact of its own, apart from the library image, and only a generator's
  world artifact is pinned and pulled.
- The lock records no `lib` for a package, so it is not self-sufficient: a
  build still reads each dependency's `wado.toml` to find its entry module.
- The lock's `integrity` is not checked against the bytes. A build pulls a
  registry package or generator by the digest the lock records, so a tag moved
  to other content does not reach it, but a component already in the shared
  cache is used unchecked. What the lock records is the digest of the
  artifact's OCI manifest, not of the downloaded bytes.
- Whether a registry package carries its `pub` items to a Wado consumer, beside
  the component's exports, is open
  ([WEP: Provider Metadata](./wep-2026-07-26-provider-metadata.md)).
