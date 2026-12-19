# Path Names — What a Path Pattern Is Matched Against

## Context

A [path pattern](./spec-path-patterns.md) reads text, and a `..` in a path is
not text a pattern can judge. Where it leads depends on the filesystem:
resolving it by text is wrong where the step before it is a symbolic link. Read
as an ordinary name, it lets `src/**` take `src/../secret`, which is the hole a
permission check through a glob falls into.

The paths a pattern is matched against come from sources that trust them
differently. A path from outside, checked against an allowlist, must not slip
past it through `..`. A path the user named, as an argument to `wado test`, is
meant to be matched where it leads: `wado test ../pkg --filter '**/*_test.wado'` from a subdirectory, or `wado test pkg/../other`. One rule
inside the matcher cannot serve both. Refusing `..` there breaks the second,
and resolving it there by text reopens the hole.

## Decision

The decision about `..` is made where a path enters, by whoever knows how far
it is trusted, and the matcher never sees one.

`PathPattern::matches` takes a `PathNames`, never text. `PathNames` holds the
names a path spells: a `.` or empty component dropped, and an absolute path's
root kept as an empty first name, which only `**` matches. A path holding `..`
spells no names, so `PathNames::parse` refuses it with
`PathNamesError::ParentComponent`. Each implementation of path patterns has the
type: `core:fs` for Wado programs, and `wado-path-pattern` for the toolchain.

Because `matches` takes no text, a caller holding a `..` gets an error to
handle rather than a silent `false`. Each source then decides:

- A path that is not trusted is refused by `parse`. Nothing more is needed.
- A path a walk reached, name by name from a root, holds no `..` by
  construction. `glob` matches one name at a time and never builds one.
- A path the user named is resolved by the filesystem when it holds a `..`. The
  CLI's `discover::resolve_spelling` canonicalizes it where it enters and spells
  it from the working directory where it lies under it, or absolute where it
  does not. Every later step reads that one spelling: the filters, the compile
  and the lookup of its package, so none of them reaches a file the others did
  not. A path without `..` keeps its spelling, so a symbolic link the user
  walked through keeps the name the user wrote.

## Known gaps

`fs::normalize` resolves `..` by text, which the spec of path patterns calls
wrong where the step before it is a symbolic link. Its answer is the path
`..`'s text describes, not necessarily the place the filesystem reaches.
