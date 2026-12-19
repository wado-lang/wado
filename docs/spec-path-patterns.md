# Path Patterns

A path pattern names a set of paths. It is Wado's one glob syntax: the
toolchain and the standard library read a pattern by the same rules, so a
pattern means the same wherever it is written.

These take one:

- `[test]` and `[format]` in the [manifest](./spec-packages.md#the-manifest).
- The `wado` options `--exclude` and `--filter`.
- A path in a [path-scoped `internal(…)`](./spec-modules.md#path-scoped-reach),
  after its leading `./` or `../` steps.
- `PathPattern` and `glob` in [`core:fs`](./stdlib-core-fs.md).

Whoever takes a pattern says what it is relative to. What git ignores is git's
to answer, so a `.gitignore` is not a path pattern.

## Components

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

A match is case-sensitive, and a name starting with `.` is not special: `*`
matches `.git`.

A `.` component is skipped, in a pattern and in a path alike, so
`./packages/*` is `packages/*`. The root of an absolute path is an empty first
component, which only a leading `**` matches.

## Paths Holding `..`

A path holding a `..` component is not matched: it spells no names a pattern
could take. Where a `..` leads depends on the filesystem, since resolving it by
text is wrong where the step before it is a symbolic link, and a pattern reads
text alone. So `src/**` never takes `src/../secret`.

Whoever has such a path decides what it is before it is matched. A path from a
source that is not trusted is refused. One the user named, as an argument to
`wado`, is resolved by the filesystem and used where it leads, matched and read
alike: from the working directory where it lies under it, as an absolute path
where it does not.

## Reserved Characters and Escapes

`?`, `[` and `\` are reserved. An unescaped `?` or `[` is an error, so a glob
written for another syntax fails where it is read rather than matching nothing.

A `\` makes the character after it stand for itself. It may precede only `*`,
`?`, `[` or `\`. So `\*` matches a name holding `*`, and `\*\*` is a component
spelled `**`, not the any-depth component.

Every other character stands for itself, `]` included.

## Malformed Patterns

A pattern is malformed, and an error where it is read, when it:

- is empty, or only `.` components,
- has an empty component (`a//b`, a leading or a trailing `/`),
- has an unescaped `**` inside a longer component (`a**`),
- has a `..` component,
- has an unescaped `?` or `[`, or
- has a `\` that is last in its component or precedes a character other than
  `*`, `?`, `[` and `\`.

## Cost

Matching a path takes time at most proportional to the path's length times the
pattern's, whatever either holds: no pattern makes a match backtrack
exponentially. A walk that matches each entry it reaches, as `glob` does,
spends that on the entry's own name, not on the path above it, so for a given
pattern a whole walk is linear in the tree it lists.

## Relation to POSIX

A well-formed pattern without `**` is a POSIX pattern used for filename
expansion (XCU 2.14.3) that means the same, except on a name starting with `.`:
POSIX keeps `*` from matching its leading `.`, and Wado does not. `**` is
Wado's own: POSIX reads it as `*`.

What POSIX adds is reserved or malformed here rather than given another
meaning: `?`, bracket expressions, and an escape of an ordinary character.
