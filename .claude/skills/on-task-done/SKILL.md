---
name: on-task-done
description: "Applies to the task-completion flow, ONLY when the user asks for it by name or explicitly asks to run that flow: never on your own initiative, and not because a task looks finished. Read this skill every time, rather than relying on memory of it."
---

# Overview

First, review the branch with `/cr`: a review answered with
`/code-review-response`, which ends with `/distill`.

Then update docs if applicable:

- docs/spec-*.md
- docs/cheatsheet.md
- docs/compiler.md and docs/optimizer.md, only when what they map changes: a
  phase, pass, or IR, or a rule that holds across phases. How one works belongs
  in its module doc.

Then run `time mise run on-task-done`, the longest task there is;
`mise tasks info on-task-done` lists what it runs. Commit the changes it
generates.

## Flaky Commands

Some commands are flaky and may segfault:

- `mise run update-golden-fixtures` — the `golden-dump` batch tool sometimes segfaults mid-run (pre-existing issue). If it fails, run the individual golden generation manually for any new fixtures, then proceed.
- `mise run test-e2e` (i.e., `cargo test --workspace --test e2e`) — the e2e test runner sometimes crashes with SIGSEGV when running all tests in parallel (pre-existing issue unrelated to compiler correctness).

If `cargo test` segfaults, reduce parallelism:

```sh
cargo test --workspace --test e2e -- --test-threads=4
```

Or run individual fixture tests directly:

```sh
cargo test --workspace --test e2e -- <fixture_name>
```
