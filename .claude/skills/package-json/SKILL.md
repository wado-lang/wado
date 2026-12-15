---
name: package-json
description: "Applies to every package.json in the repository: adding, changing or removing an npm dependency. Read this skill every time, rather than relying on memory of it."
---

# package.json

Software that cannot take the next release of its dependencies dies. A
dist-tag in place of a version range keeps every `package.json` on the newest
release without anyone choosing to move it. Where a directory commits a
lockfile, it fixes what a checkout installs, and Dependabot moves it. The
benchmarks commit none, so they measure against the newest release of each.

## Versions

- Write `"latest"` for every dependency, `devDependencies` included.
- `latest` is a dist-tag, not "the newest version". Some packages publish their
  newest line under another tag, and `latest` then installs an older release
  without a warning. For such a package write that tag (`"next"`).
  `npm view <package> dist-tags` shows the tags.
- Leave a package undeclared when another dependency's `peerDependencies` names
  it, even where your code imports it. npm installs the peer on its own, within
  the range required, where a direct `"latest"` could fall outside it.
  `@vscode/wasm-wasi-lsp` in `wado-vscode/` brings `vscode-languageclient` and
  `@vscode/wasm-wasi` this way.
- `@types/vscode` takes the newest release that is not above `engines.vscode`,
  as a `~` range: `vsce` refuses a dist-tag there, and a newer one. Raise both
  together, `engines.vscode` to the newest VS Code. Wado is too new to support
  an older one.

## Pins

A pin (an exact version) is allowed only where the newest release has a clear
bug, and supporting it would bend this repository around that bug. It is not
allowed because the newest release needs work here.

A pin carries its reason beside it, in a `"//"` key of the same
`package.json`: the bug and the upstream issue, written fully qualified
(`bytecodealliance/jco#123`). Remove the pin once a release fixes the bug.

## Updates

Dependabot updates the lockfile of each directory listed under its `npm` entry
in `.github/dependabot.yml`. A new directory with a `package-lock.json` is
added to that list.
