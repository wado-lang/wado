# Paths

A path is text, and it names what its spelling says. The toolchain and the
standard library fold a path by the same rules. The cases both are tested
against are in
[`wado-compiler/lib/core/fs/paths.json`](../wado-compiler/lib/core/fs/paths.json).

Folding a path never asks the filesystem. A query would make the answer depend
on the filesystem's state when it ran, which no reader of the source can see.

## Components

Only `/` separates components. `\` is a character of a name on every host, so
`a\b` is one name.

A path folds as follows:

- An empty component and a `.` component are dropped.
- A `..` cancels the name before it. A symbolic link is not followed: `link/..`
  is the base whatever `link` points to, as in the shell's logical `cd`.
- A `..` with no name before it stays in a relative path, and is dropped at a
  root.
- The base itself is written `.`.
- A relative path that starts with a name starts with `./`. A folded relative
  path is then also the specifier a `use` writes for it, which `./` or `../`
  must start.

## Roots

A path that starts with a root is rooted:

| Root    | Spelling          |
| ------- | ----------------- |
| POSIX   | `/`               |
| A drive | `C:/`             |
| A share | `//server/share/` |

A drive is one ASCII letter, a `:` and a `/`. Its letter keeps its case. A root
is recognized on every host, so `C:x` is never a relative name.

These spellings are refused:

- A drive with no `/` after its `:`, such as `C:` or `C:a`. It names a
  directory relative to the drive's current one, which only the host knows.
- A share with no share name, such as `//server`.
- A path whose first component, once folded, holds a `:` after one ASCII
  letter, such as `a:b` or `x/../C:a`. It starts as a drive does.

## Host Paths

A path the host gives, such as a command-line argument or a directory the
operating system returns, becomes a spelling where it enters. On Windows:

- `\` separates components.
- `\\?\C:\x` is spelled `C:/x`.
- `\\?\UNC\server\share\x` is spelled `//server/share/x`.
- A drive's letter is spelled in upper case, since `c:\` and `C:\` are one
  drive.
- A drive-relative path is made absolute against the drive's current directory.

On any other host, the path is its own spelling.

## Where Each Reads

`core:fs` names files under its preopen. `Path::parse` folds a spelling and
refuses, with `FsError` `NotPermitted`, one that is rooted or whose `..` climbs
past the preopen. Every `core:fs` function that takes a path folds it this way
first.

The toolchain keeps a relative path's leading `..`. It never spells one rooted
path relative to another under a different root.

## Cases

| Path          | `core:fs`  | The toolchain  |
| ------------- | ---------- | -------------- |
| `""`          | `.`        | `.`            |
| `a/`          | `./a`      | `./a`          |
| `a/./b`       | `./a/b`    | `./a/b`        |
| `a/../b`      | `./b`      | `./b`          |
| `a\..\b`      | `./a\..\b` | `./a\..\b`     |
| `../a`        | refused    | `../a`         |
| `a/../../b`   | refused    | `../b`         |
| `/a/../b`     | refused    | `/b`           |
| `/..`         | refused    | `/`            |
| `C:/a/../b`   | refused    | `C:/b`         |
| `//srv/share` | refused    | `//srv/share/` |
| `C:a`         | refused    | refused        |
| `x/../C:a`    | refused    | refused        |
| `a/C:b`       | `./a/C:b`  | `./a/C:b`      |
| `//srv`       | refused    | refused        |
