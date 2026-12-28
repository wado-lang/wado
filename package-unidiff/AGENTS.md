# Unidiff Development Guide

Unidiff reads a unified diff, such as `git diff` prints: what each line is, the
files a change touches, and the lines it adds or replaces. It computes no
diff. The `wado-package-standard` skill says where each kind of file goes.

- [`README.md`](./README.md) — the user manual.
- [`tests/spec_test.wado`](./tests/spec_test.wado) — what the package answers for
  every change, stated by writing the change as a diff. A change of behaviour
  starts there, from what `git` or `diff` prints.

## Architecture

`diff_lines` is the one reader: it tells each line's `DiffLine` by its first
characters and by whether it sits inside a hunk. `old_ranges`, `diff_files` and
`AddedLines` each fold its output, and none reads the text again.
