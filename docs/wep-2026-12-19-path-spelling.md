# Paths Are Defined by Their Spelling

## Context

Two things are asked of a path:

- It must not reach a file the user did not mean, by a `..` or a root slipped
  into it.
- What it names must be predictable from the source. Asking the filesystem
  where a `..` leads makes the answer depend on the filesystem's state when it
  ran.

The two pull against each other only where a symbolic link precedes a `..`.
Resolving `link/..` by text gives the link's directory. Resolving it on the
filesystem gives the target's parent, which the reader cannot see.

The toolchain and the standard library also folded paths differently. Much of
the toolchain must build for `wasm32-unknown-unknown`, so it never asks the
filesystem and folds by text. `core:fs` both folded by text (`fs::normalize`)
and offered `PathNames`, which refused a `..` outright. `\` separated on Windows
hosts only, so one source folded differently by host. On the Windows CI host,
the drive forms broke one by one:

- A verbatim `\\?\D:` was spelled `/?/D:`.
- A path on another drive was made relative as `../../..`.
- `C:/` was read as relative.
- A drive-relative `C:shared` was read as a name.

## Decision

A path names what its spelling says. [Paths](./spec-paths.md) states the
rules, and `wado-compiler/lib/core/fs/paths.json` holds the cases both the
toolchain and `core:fs` are tested against.

A symbolic link before a `..` is not followed, as in the shell's logical `cd`.
That gives up the physical answer in that one case, and buys a fold that is the
same on every host and at every time. Confinement no longer rests on the fold:
`core:fs` refuses a spelling that is rooted or climbs past its preopen, and the
host confines the preopen itself.

Only `/` separates, on every host. A host path becomes a spelling at one entry
point, where the host's rules apply once. The roots `/`, `C:/` and
`//server/share/` are recognized on every host, with no conditional
compilation. The cost is that a Linux name such as `C:x` reads as a drive and
is refused, and that is accepted. A drive-relative spelling is refused, since
only the host knows the drive's current directory; the host entry makes such a
path absolute. Two paths under different roots are never spelled relative to
each other.

`core:fs` has one public path type, `Path`, which holds the folded spelling.
`PathPattern::matches` takes a `Path`. A `Path` method replaces each free
function that read path text: `join`, `parent`, `file_name`, `file_stem` and
`extension`. `fs::normalize` is `Path::parse`. Every function that takes a path
still takes text, and folds it first.

A directory listing can hold a name the spelling would not keep as one name,
such as `C:x` at the preopen. A walk yields such an entry as an error and goes
on.

## Roadmap

1. The toolchain folds by `paths.json`: `wado-compiler`'s `path`,
   `wado-manifest` and `wado-lsp` share one fold, tested against the cases, and
   `\` separates nowhere in it.
2. One host entry turns a host path into a spelling, holding the Windows
   conversions. Every path the CLI and the host take from the operating system
   passes through it.
3. `wado-cli`'s `discover::resolve_spelling` folds a path the user named by
   text, as `core:fs` does, rather than asking the filesystem.

## Known gaps

The toolchain still separates on `\` on Windows hosts, keeps an explicit
leading `./`, and resolves a user-named path holding `..` on the filesystem,
until the roadmap is done.
